mod io_tracker;
mod liveness;
mod process_filter;
mod process_tree;

pub use liveness::{is_os_pid_alive, snapshot_os_descendant_processes, OsProcessSnapshot};

use crate::events::RawKernelEvent;
use crate::nt_paths::NtPathMapper;
use gamesaver_ipc_proto::{
    DaemonToAgent, FileSemanticOp, NormalizedFileEvent, NormalizedRegistryEvent, ProcessNodeInfo,
    RegistrySemanticOp, SessionCaptureMode, WatchlistEntry,
};
use process_filter::normalize_dos_lower;
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

const MAX_OPEN_FILE_HANDLES: usize = 16_384;
pub(super) const MAX_EVENTS_PER_IPC_BATCH: usize = 256;

#[derive(Debug, Clone)]
pub struct AggregatorConfig {
    /// 进程总存活时长低于此阈值即退出时，进入 Launcher Handoff 宽限态
    pub short_session_threshold_ms: i64,
    /// Launcher Handoff 最大等待窗口（默认 180 秒，覆盖慢速启动器/防破解壳/Steam 重启转交）
    pub launcher_handoff_window_ms: i64,
    /// 正常会话最后一个进程退出后的冲刷宽限（默认 2 秒，收齐延迟到达的 FileClose）
    pub normal_exit_flush_ms: i64,
    /// 批量聚合推送间隔（默认 200ms）
    pub batch_flush_interval_ms: i64,
    /// 有界内存队列上限（触发背压时丢弃低优先事件并发出 TelemetryGap）
    pub max_buffered_events: usize,
}

impl Default for AggregatorConfig {
    fn default() -> Self {
        Self {
            short_session_threshold_ms: 15_000,
            launcher_handoff_window_ms: 180_000,
            normal_exit_flush_ms: 2_000,
            batch_flush_interval_ms: 200,
            max_buffered_events: 8_192,
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct OpenFileState {
    pub(super) dos_path: String,
    pub(super) read_bytes: u64,
    pub(super) write_bytes: u64,
    pub(super) was_read_before_write: bool,
    pub(super) created: bool,
    pub(super) deleted: bool,
    pub(super) renamed_to: Option<String>,
    pub(super) last_ts_ms: i64,
}

#[derive(Debug, Clone)]
pub(super) struct ActiveSessionState {
    pub(super) session_id: String,
    pub(super) game_id: String,
    pub(super) install_root_lower: String,
    /// 自解压便携游戏在会话期间解包到 `%TEMP%\<subdir>` 产生的动态运行时根目录（最多保留 16 个）
    pub(super) extra_runtime_roots: Vec<String>,
    pub(super) executable_paths_lower: Vec<String>,
    pub(super) mode: SessionCaptureMode,
    pub(super) started_at_ms: i64,
    pub(super) blocking_pids: HashSet<u32>,
    pub(super) all_pids: HashSet<u32>,
    pub(super) saw_platform_launcher_child: bool,
    pub(super) handoff_deadline_ms: Option<i64>,
    pub(super) last_activity_ms: i64,
    pub(super) pending_files: Vec<NormalizedFileEvent>,
    pub(super) pending_regs: Vec<NormalizedRegistryEvent>,
    pub(super) last_flush_ms: i64,
    pub(super) total_file_events: u64,
    pub(super) total_registry_events: u64,
    pub(super) had_telemetry_gap: bool,
    pub(super) protected_file_prefixes: Vec<String>,
}

/// 纯内存三合一实时内核事件聚合器（完全时钟驱动、零异步竞态、支持确定性离线回放）
pub struct TelemetryAggregator {
    verified_user_sid: String,
    mapper: NtPathMapper,
    pub(super) config: AggregatorConfig,
    pub(super) watchlist: Vec<WatchlistEntry>,
    pub(super) sessions: HashMap<String, ActiveSessionState>,
    pub(super) pid_to_session: HashMap<u32, String>,
    pub(super) open_files: HashMap<(u32, u64), OpenFileState>,
    /// 记录最近写入且关闭的临时/常规路径，用于辅助判定原子替换
    pub(super) recent_written_paths: HashMap<(u32, String), (i64, u64, bool)>,
    pub(super) buffered_event_count: usize,
}

impl TelemetryAggregator {
    pub fn new(
        verified_user_sid: impl Into<String>,
        mapper: NtPathMapper,
        config: AggregatorConfig,
    ) -> Self {
        Self {
            verified_user_sid: verified_user_sid.into(),
            mapper,
            config,
            watchlist: Vec::new(),
            sessions: HashMap::new(),
            pid_to_session: HashMap::new(),
            open_files: HashMap::new(),
            recent_written_paths: HashMap::new(),
            buffered_event_count: 0,
        }
    }

    pub fn update_watchlist(&mut self, entries: Vec<WatchlistEntry>) {
        self.watchlist = entries
            .into_iter()
            .map(|mut e| {
                e.executable_paths = e
                    .executable_paths
                    .into_iter()
                    .map(|p| normalize_dos_lower(&p))
                    .collect();
                e.install_root = normalize_dos_lower(&e.install_root);
                e.protected_file_prefixes = e
                    .protected_file_prefixes
                    .into_iter()
                    .map(|p| normalize_dos_lower(&p))
                    .collect();
                e.protected_registry_prefixes = e
                    .protected_registry_prefixes
                    .into_iter()
                    .map(|p| p.trim().replace('/', "\\").to_ascii_lowercase())
                    .collect();
                e
            })
            .collect();
    }

    /// 决定是否需要打开内核 File / Registry Provider：仅在至少存在 1 个活跃游戏会话时开启
    pub fn should_io_providers_be_enabled(&self) -> bool {
        !self.sessions.is_empty()
    }

    pub fn active_session_count(&self) -> u32 {
        self.sessions.len() as u32
    }

    /// 平台内主动启动游戏时显式挂载会话（即使早于或晚于 ProcessStart 均可幂等合流）
    pub fn attach_game_session(
        &mut self,
        game_id: &str,
        root_pid: u32,
        mode: SessionCaptureMode,
        now_ms: i64,
    ) -> Vec<DaemonToAgent> {
        if let Some(existing_sid) = self.pid_to_session.get(&root_pid).cloned() {
            if let Some(sess) = self.sessions.get_mut(&existing_sid) {
                sess.mode = mode;
                return Vec::new();
            }
        }
        if let Some(existing_sid) = self
            .sessions
            .values()
            .find(|s| s.game_id == game_id)
            .map(|s| s.session_id.clone())
        {
            if let Some(sess) = self.sessions.get_mut(&existing_sid) {
                sess.mode = mode;
                sess.blocking_pids.insert(root_pid);
                sess.all_pids.insert(root_pid);
                sess.handoff_deadline_ms = None;
                self.pid_to_session.insert(root_pid, existing_sid.clone());
                return vec![DaemonToAgent::ProcessTreeUpdated {
                    session_id: existing_sid,
                    added_pids: vec![ProcessNodeInfo {
                        pid: root_pid,
                        ppid: 0,
                        image_path: String::new(),
                        started_at_ms: now_ms,
                    }],
                }];
            }
        }

        let wl = self.watchlist.iter().find(|w| w.game_id == game_id).cloned();
        let session_id = Uuid::new_v4().to_string();
        let image_path = wl
            .as_ref()
            .and_then(|w| w.executable_paths.first().cloned())
            .unwrap_or_default();
        let state = ActiveSessionState {
            session_id: session_id.clone(),
            game_id: game_id.to_string(),
            install_root_lower: wl.as_ref().map(|w| w.install_root.clone()).unwrap_or_default(),
            extra_runtime_roots: Vec::new(),
            executable_paths_lower: wl
                .as_ref()
                .map(|w| w.executable_paths.clone())
                .unwrap_or_default(),
            mode,
            started_at_ms: now_ms,
            blocking_pids: HashSet::from([root_pid]),
            all_pids: HashSet::from([root_pid]),
            saw_platform_launcher_child: false,
            handoff_deadline_ms: None,
            last_activity_ms: now_ms,
            pending_files: Vec::new(),
            pending_regs: Vec::new(),
            last_flush_ms: now_ms,
            total_file_events: 0,
            total_registry_events: 0,
            had_telemetry_gap: false,
            protected_file_prefixes: wl
                .as_ref()
                .map(|w| w.protected_file_prefixes.clone())
                .unwrap_or_default(),
        };
        self.sessions.insert(session_id.clone(), state);
        self.pid_to_session.insert(root_pid, session_id.clone());
        vec![DaemonToAgent::GameSessionStarted {
            session_id,
            game_id: game_id.to_string(),
            root_pid,
            image_path,
            started_at_ms: now_ms,
            mode,
        }]
    }

    /// 将已先于 `AttachGameSession` 派生的现存后代进程纳入追踪树（经与实时 ETW 完全相同的角色过滤）
    pub fn adopt_existing_descendants(
        &mut self,
        root_pid: u32,
        descendants: &[OsProcessSnapshot],
        now_ms: i64,
    ) -> Vec<DaemonToAgent> {
        if !self.pid_to_session.contains_key(&root_pid) || descendants.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::new();
        for desc in descendants {
            if self.pid_to_session.contains_key(&desc.pid) || desc.image_dos_path.is_empty() {
                continue;
            }
            let dos_lower = normalize_dos_lower(&desc.image_dos_path);
            self.handle_process_start(
                now_ms,
                desc.pid,
                desc.ppid,
                desc.image_dos_path.clone(),
                dos_lower,
                &mut out,
            );
        }
        out
    }

    pub fn flush_and_stop_session(&mut self, session_id: &str, now_ms: i64) -> Vec<DaemonToAgent> {
        let mut out = Vec::new();
        if let Some(mut sess) = self.sessions.remove(session_id) {
            self.drain_session_batches(&mut sess, &mut out);
            for pid in &sess.all_pids {
                self.pid_to_session.remove(pid);
            }
            out.push(DaemonToAgent::GameSessionExited {
                session_id: sess.session_id,
                game_id: sess.game_id,
                ended_at_ms: now_ms,
                total_file_events: sess.total_file_events,
                total_registry_events: sess.total_registry_events,
                had_telemetry_gap: sess.had_telemetry_gap,
            });
        }
        out
    }

    /// 定期对照操作系统进程存活态对账：若 ETW `ProcessStop` 偶发丢失或短命进程在 Attach 前已退出，
    /// 及时补发退出状态转换，确保会话绝不永久滞留在「守护运行中」。
    pub fn reconcile_process_liveness<F>(&mut self, now_ms: i64, mut is_alive: F) -> Vec<DaemonToAgent>
    where
        F: FnMut(u32) -> bool,
    {
        if self.sessions.is_empty() {
            return Vec::new();
        }
        let mut dead_pids = Vec::new();
        for sess in self.sessions.values() {
            for &pid in &sess.blocking_pids {
                if !is_alive(pid) {
                    dead_pids.push(pid);
                }
            }
        }
        let mut out = Vec::new();
        for pid in dead_pids {
            self.handle_process_stop(now_ms, pid, &mut out);
        }
        out
    }

    /// 消费单条内核原始事件并产出需要推送给 Agent 的聚合消息
    pub fn ingest(&mut self, event: RawKernelEvent) -> Vec<DaemonToAgent> {
        let mut out = Vec::new();
        match event {
            RawKernelEvent::ProcessStart {
                ts_ms,
                pid,
                ppid,
                image_nt_path,
                ..
            } => {
                let dos_path = self.mapper.nt_to_dos(&image_nt_path);
                let dos_lower = normalize_dos_lower(&dos_path);
                self.handle_process_start(ts_ms, pid, ppid, dos_path, dos_lower, &mut out);
            }
            RawKernelEvent::ProcessStop { ts_ms, pid, .. } => {
                self.handle_process_stop(ts_ms, pid, &mut out);
            }
            RawKernelEvent::FileCreate {
                ts_ms,
                pid,
                file_obj,
                nt_path,
                create_disposition,
            } => {
                if !self.pid_to_session.contains_key(&pid) {
                    return out;
                }
                let dos_path = self.mapper.nt_to_dos(&nt_path);
                if self.open_files.len() >= MAX_OPEN_FILE_HANDLES
                    && !self.open_files.contains_key(&(pid, file_obj))
                {
                    if let Some(oldest_key) = self
                        .open_files
                        .iter()
                        .min_by_key(|(_, st)| st.last_ts_ms)
                        .map(|(k, _)| *k)
                    {
                        self.open_files.remove(&oldest_key);
                    }
                }
                self.open_files.insert(
                    (pid, file_obj),
                    OpenFileState {
                        dos_path,
                        read_bytes: 0,
                        write_bytes: 0,
                        was_read_before_write: false,
                        created: create_disposition >= 2,
                        deleted: false,
                        renamed_to: None,
                        last_ts_ms: ts_ms,
                    },
                );
            }
            RawKernelEvent::FileRead {
                ts_ms,
                pid,
                file_obj,
                bytes,
            } => {
                if let Some(st) = self.open_files.get_mut(&(pid, file_obj)) {
                    st.read_bytes = st.read_bytes.saturating_add(bytes as u64);
                    st.last_ts_ms = ts_ms;
                }
            }
            RawKernelEvent::FileWrite {
                ts_ms,
                pid,
                file_obj,
                bytes,
            } => {
                if let Some(st) = self.open_files.get_mut(&(pid, file_obj)) {
                    if st.write_bytes == 0 && st.read_bytes > 0 {
                        st.was_read_before_write = true;
                    }
                    st.write_bytes = st.write_bytes.saturating_add(bytes as u64);
                    st.last_ts_ms = ts_ms;
                }
            }
            RawKernelEvent::FileRename {
                ts_ms,
                pid,
                file_obj,
                new_nt_path,
            } => {
                if !self.pid_to_session.contains_key(&pid) {
                    return out;
                }
                let new_dos = self.mapper.nt_to_dos(&new_nt_path);
                if let Some(st) = self.open_files.get_mut(&(pid, file_obj)) {
                    st.renamed_to = Some(new_dos);
                    st.last_ts_ms = ts_ms;
                } else {
                    let ev = NormalizedFileEvent {
                        ts_ms,
                        pid,
                        dos_path: new_dos,
                        op: FileSemanticOp::AtomicReplace,
                        write_bytes: 0,
                        was_read_before_write: false,
                    };
                    self.push_file_event(pid, ev, &mut out);
                }
            }
            RawKernelEvent::FileDelete {
                ts_ms,
                pid,
                file_obj,
            } => {
                if let Some(st) = self.open_files.get_mut(&(pid, file_obj)) {
                    st.deleted = true;
                    st.last_ts_ms = ts_ms;
                }
            }
            RawKernelEvent::FileClose {
                ts_ms,
                pid,
                file_obj,
            } => {
                if let Some(st) = self.open_files.remove(&(pid, file_obj)) {
                    self.finalize_closed_file(ts_ms, pid, st, &mut out);
                }
            }
            RawKernelEvent::RegSetValue {
                ts_ms,
                pid,
                key_nt_path,
                value_name,
                value_type,
                data_len,
            } => {
                if !self.pid_to_session.contains_key(&pid) {
                    return out;
                }
                if let Some(tpl) = self
                    .mapper
                    .normalize_user_registry_path(&key_nt_path, &self.verified_user_sid)
                {
                    let ev = NormalizedRegistryEvent {
                        ts_ms,
                        pid,
                        template_key_path: tpl,
                        value_name,
                        value_type,
                        data_len,
                        op: RegistrySemanticOp::SetValue,
                    };
                    self.push_registry_event(pid, ev, &mut out);
                }
            }
            RawKernelEvent::RegDeleteVal {
                ts_ms,
                pid,
                key_nt_path,
                value_name,
            } => {
                if !self.pid_to_session.contains_key(&pid) {
                    return out;
                }
                if let Some(tpl) = self
                    .mapper
                    .normalize_user_registry_path(&key_nt_path, &self.verified_user_sid)
                {
                    let ev = NormalizedRegistryEvent {
                        ts_ms,
                        pid,
                        template_key_path: tpl,
                        value_name,
                        value_type: 0,
                        data_len: 0,
                        op: RegistrySemanticOp::DeleteValue,
                    };
                    self.push_registry_event(pid, ev, &mut out);
                }
            }
        }
        out
    }

    /// 定期推进时钟：冲刷超过 200ms 的聚合批次，并收口超时的 HandoffGrace / ExitFlush 会话
    pub fn tick(&mut self, now_ms: i64) -> Vec<DaemonToAgent> {
        let mut out = Vec::new();
        let mut expired_sessions = Vec::new();

        for (sid, sess) in &mut self.sessions {
            let need_flush = (!sess.pending_files.is_empty() || !sess.pending_regs.is_empty())
                && (now_ms - sess.last_flush_ms >= self.config.batch_flush_interval_ms);
            if need_flush {
                if !sess.pending_files.is_empty() {
                    let count = sess.pending_files.len();
                    self.buffered_event_count = self.buffered_event_count.saturating_sub(count);
                    let all_files = std::mem::take(&mut sess.pending_files);
                    for chunk in all_files.chunks(MAX_EVENTS_PER_IPC_BATCH) {
                        out.push(DaemonToAgent::FileActivityBatch {
                            session_id: sid.clone(),
                            events: chunk.to_vec(),
                        });
                    }
                }
                if !sess.pending_regs.is_empty() {
                    let count = sess.pending_regs.len();
                    self.buffered_event_count = self.buffered_event_count.saturating_sub(count);
                    let all_regs = std::mem::take(&mut sess.pending_regs);
                    for chunk in all_regs.chunks(MAX_EVENTS_PER_IPC_BATCH) {
                        out.push(DaemonToAgent::RegistryActivityBatch {
                            session_id: sid.clone(),
                            events: chunk.to_vec(),
                        });
                    }
                }
                sess.last_flush_ms = now_ms;
            }

            if let Some(deadline) = sess.handoff_deadline_ms {
                if sess.blocking_pids.is_empty() && now_ms >= deadline {
                    expired_sessions.push(sid.clone());
                }
            }
        }

        for sid in expired_sessions {
            out.extend(self.flush_and_stop_session(&sid, now_ms));
        }

        out
    }
}
