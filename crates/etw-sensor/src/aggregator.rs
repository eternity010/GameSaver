use crate::events::RawKernelEvent;
use crate::nt_paths::NtPathMapper;
use gamesaver_ipc_proto::{
    DaemonToAgent, FileSemanticOp, GapReason, NormalizedFileEvent, NormalizedRegistryEvent,
    ProcessNodeInfo, RegistrySemanticOp, SessionCaptureMode, WatchlistEntry,
};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

const NON_BLOCKING_HELPER_EXES: &[&str] = &[
    "werfault.exe",
    "wermgr.exe",
    "conhost.exe",
    "crashpad_handler.exe",
    "unitycrashhandler64.exe",
    "unitycrashhandler32.exe",
    "crashreportclient.exe",
];

#[derive(Debug, Clone)]
pub struct AggregatorConfig {
    /// 进程总存活时长低于此阈值即退出时，进入 Launcher Handoff 宽限态
    pub short_session_threshold_ms: i64,
    /// Launcher Handoff 最大等待窗口（默认 180 秒，覆盖慢速启动器/防破解壳/登录器转交）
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
struct OpenFileState {
    dos_path: String,
    read_bytes: u64,
    write_bytes: u64,
    was_read_before_write: bool,
    created: bool,
    deleted: bool,
    renamed_to: Option<String>,
    last_ts_ms: i64,
}

#[derive(Debug, Clone)]
struct ActiveSessionState {
    session_id: String,
    game_id: String,
    install_root_lower: String,
    mode: SessionCaptureMode,
    started_at_ms: i64,
    blocking_pids: HashSet<u32>,
    all_pids: HashSet<u32>,
    handoff_deadline_ms: Option<i64>,
    last_activity_ms: i64,
    pending_files: Vec<NormalizedFileEvent>,
    pending_regs: Vec<NormalizedRegistryEvent>,
    last_flush_ms: i64,
    total_file_events: u64,
    total_registry_events: u64,
    had_telemetry_gap: bool,
    protected_file_prefixes: Vec<String>,
}

/// 纯内存三合一实时内核事件聚合器（完全时钟驱动、零异步竞态、支持确定性离线回放）
pub struct TelemetryAggregator {
    verified_user_sid: String,
    mapper: NtPathMapper,
    config: AggregatorConfig,
    watchlist: Vec<WatchlistEntry>,
    sessions: HashMap<String, ActiveSessionState>,
    pid_to_session: HashMap<u32, String>,
    open_files: HashMap<(u32, u64), OpenFileState>,
    /// 记录最近写入且关闭的临时/常规路径，用于辅助判定原子替换
    recent_written_paths: HashMap<(u32, String), (i64, u64, bool)>,
    buffered_event_count: usize,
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
        // 查找已存在的同游戏 Handoff 会话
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
            mode,
            started_at_ms: now_ms,
            blocking_pids: HashSet::from([root_pid]),
            all_pids: HashSet::from([root_pid]),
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
                self.open_files.insert(
                    (pid, file_obj),
                    OpenFileState {
                        dos_path,
                        read_bytes: 0,
                        write_bytes: 0,
                        was_read_before_write: false,
                        created: create_disposition >= 2, // CREATE_NEW/CREATE_ALWAYS/OPEN_ALWAYS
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
                    // 即使未见 FileCreate，单独收到 Rename 也按原子替换处理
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
                    out.push(DaemonToAgent::FileActivityBatch {
                        session_id: sid.clone(),
                        events: std::mem::take(&mut sess.pending_files),
                    });
                }
                if !sess.pending_regs.is_empty() {
                    let count = sess.pending_regs.len();
                    self.buffered_event_count = self.buffered_event_count.saturating_sub(count);
                    out.push(DaemonToAgent::RegistryActivityBatch {
                        session_id: sid.clone(),
                        events: std::mem::take(&mut sess.pending_regs),
                    });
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

    fn handle_process_start(
        &mut self,
        ts_ms: i64,
        pid: u32,
        ppid: u32,
        dos_path: String,
        dos_lower: String,
        out: &mut Vec<DaemonToAgent>,
    ) {
        let is_non_blocking_helper = is_non_blocking_helper_exe(&dos_lower);

        // 情况 A：父进程已在追踪进程树内
        if let Some(sid) = self.pid_to_session.get(&ppid).cloned() {
            if let Some(sess) = self.sessions.get_mut(&sid) {
                sess.all_pids.insert(pid);
                if !is_non_blocking_helper {
                    sess.blocking_pids.insert(pid);
                    sess.handoff_deadline_ms = None;
                }
                sess.last_activity_ms = ts_ms;
                self.pid_to_session.insert(pid, sid.clone());
                out.push(DaemonToAgent::ProcessTreeUpdated {
                    session_id: sid,
                    added_pids: vec![ProcessNodeInfo {
                        pid,
                        ppid,
                        image_path: dos_path,
                        started_at_ms: ts_ms,
                    }],
                });
            }
            return;
        }

        // 情况 B：存在正处于 Launcher Handoff 宽限态的同目录游戏会话
        let handoff_sid = self
            .sessions
            .values()
            .find(|s| {
                s.handoff_deadline_ms.is_some()
                    && !s.install_root_lower.is_empty()
                    && path_is_under(&dos_lower, &s.install_root_lower)
            })
            .map(|s| s.session_id.clone());

        if let Some(sid) = handoff_sid {
            if let Some(sess) = self.sessions.get_mut(&sid) {
                sess.all_pids.insert(pid);
                if !is_non_blocking_helper {
                    sess.blocking_pids.insert(pid);
                    sess.handoff_deadline_ms = None;
                }
                sess.last_activity_ms = ts_ms;
                self.pid_to_session.insert(pid, sid.clone());
                out.push(DaemonToAgent::ProcessTreeUpdated {
                    session_id: sid,
                    added_pids: vec![ProcessNodeInfo {
                        pid,
                        ppid,
                        image_path: dos_path,
                        started_at_ms: ts_ms,
                    }],
                });
            }
            return;
        }

        // 情况 C：匹配 Watchlist 中已知游戏主程序（包括脱离平台从桌面/Steam 直接启动）
        if let Some(wl) = self
            .watchlist
            .iter()
            .find(|w| w.executable_paths.contains(&dos_lower))
            .cloned()
        {
            // 若该游戏已有活跃会话（如多开/重复启动子引导器），归并入现有会话
            if let Some(existing_sid) = self
                .sessions
                .values()
                .find(|s| s.game_id == wl.game_id)
                .map(|s| s.session_id.clone())
            {
                if let Some(sess) = self.sessions.get_mut(&existing_sid) {
                    sess.all_pids.insert(pid);
                    if !is_non_blocking_helper {
                        sess.blocking_pids.insert(pid);
                        sess.handoff_deadline_ms = None;
                    }
                    self.pid_to_session.insert(pid, existing_sid.clone());
                    out.push(DaemonToAgent::ProcessTreeUpdated {
                        session_id: existing_sid,
                        added_pids: vec![ProcessNodeInfo {
                            pid,
                            ppid,
                            image_path: dos_path,
                            started_at_ms: ts_ms,
                        }],
                    });
                }
                return;
            }

            let session_id = Uuid::new_v4().to_string();
            let state = ActiveSessionState {
                session_id: session_id.clone(),
                game_id: wl.game_id.clone(),
                install_root_lower: wl.install_root.clone(),
                mode: wl.default_mode,
                started_at_ms: ts_ms,
                blocking_pids: HashSet::from([pid]),
                all_pids: HashSet::from([pid]),
                handoff_deadline_ms: None,
                last_activity_ms: ts_ms,
                pending_files: Vec::new(),
                pending_regs: Vec::new(),
                last_flush_ms: ts_ms,
                total_file_events: 0,
                total_registry_events: 0,
                had_telemetry_gap: false,
                protected_file_prefixes: wl.protected_file_prefixes.clone(),
            };
            self.sessions.insert(session_id.clone(), state);
            self.pid_to_session.insert(pid, session_id.clone());
            out.push(DaemonToAgent::GameSessionStarted {
                session_id,
                game_id: wl.game_id,
                root_pid: pid,
                image_path: dos_path,
                started_at_ms: ts_ms,
                mode: wl.default_mode,
            });
        }
    }

    fn handle_process_stop(&mut self, ts_ms: i64, pid: u32, _out: &mut Vec<DaemonToAgent>) {
        // 清理该退净进程的未闭文件表
        self.open_files.retain(|(p, _), _| *p != pid);
        self.recent_written_paths.retain(|(p, _), _| *p != pid);

        let Some(sid) = self.pid_to_session.get(&pid).cloned() else {
            return;
        };
        if let Some(sess) = self.sessions.get_mut(&sid) {
            sess.blocking_pids.remove(&pid);
            if sess.blocking_pids.is_empty() {
                let runtime_ms = ts_ms - sess.started_at_ms;
                let grace = if runtime_ms < self.config.short_session_threshold_ms {
                    // 短命进程退出 -> 进入 180s Launcher Handoff 宽限期等待真游戏进程接管
                    self.config.launcher_handoff_window_ms
                } else {
                    self.config.normal_exit_flush_ms
                };
                sess.handoff_deadline_ms = Some(ts_ms + grace);
            }
        }
    }

    fn finalize_closed_file(
        &mut self,
        ts_ms: i64,
        pid: u32,
        st: OpenFileState,
        out: &mut Vec<DaemonToAgent>,
    ) {
        if let Some(target_dos) = st.renamed_to {
            // Rename 事件：结合原临时文件的写入量归并为高层 AtomicReplace
            let src_lower = normalize_dos_lower(&st.dos_path);
            let prev = self.recent_written_paths.remove(&(pid, src_lower));
            let write_bytes = if st.write_bytes > 0 {
                st.write_bytes
            } else {
                prev.map(|(_, b, _)| b).unwrap_or(0)
            };
            let was_rmw = st.was_read_before_write || prev.map(|(_, _, r)| r).unwrap_or(false);
            let ev = NormalizedFileEvent {
                ts_ms,
                pid,
                dos_path: target_dos,
                op: FileSemanticOp::AtomicReplace,
                write_bytes,
                was_read_before_write: was_rmw,
            };
            self.push_file_event(pid, ev, out);
            return;
        }

        if st.deleted {
            let ev = NormalizedFileEvent {
                ts_ms,
                pid,
                dos_path: st.dos_path,
                op: FileSemanticOp::Delete,
                write_bytes: 0,
                was_read_before_write: false,
            };
            self.push_file_event(pid, ev, out);
            return;
        }

        if st.write_bytes == 0 {
            return;
        }

        let dos_lower = normalize_dos_lower(&st.dos_path);
        self.recent_written_paths
            .insert((pid, dos_lower), (ts_ms, st.write_bytes, st.was_read_before_write));

        let op = if st.created {
            FileSemanticOp::CreateAndWrite
        } else {
            FileSemanticOp::ModifyInPlace
        };
        let ev = NormalizedFileEvent {
            ts_ms,
            pid,
            dos_path: st.dos_path,
            op,
            write_bytes: st.write_bytes,
            was_read_before_write: st.was_read_before_write,
        };
        self.push_file_event(pid, ev, out);
    }

    fn push_file_event(
        &mut self,
        pid: u32,
        ev: NormalizedFileEvent,
        out: &mut Vec<DaemonToAgent>,
    ) {
        let Some(sid) = self.pid_to_session.get(&pid).cloned() else {
            return;
        };
        let Some(sess) = self.sessions.get_mut(&sid) else {
            return;
        };

        // GuardAndAdapt 模式下，对纯系统噪声路径做前置裁剪，但保留受保护路径及游戏/用户目录新写入（支撑持续自适应发现）
        if sess.mode == SessionCaptureMode::GuardAndAdapt {
            let lower = normalize_dos_lower(&ev.dos_path);
            let hits_protected = sess
                .protected_file_prefixes
                .iter()
                .any(|p| path_is_under(&lower, p));
            if !hits_protected && is_obvious_sensor_noise(&lower) {
                return;
            }
        }

        if self.buffered_event_count >= self.config.max_buffered_events {
            if !sess.had_telemetry_gap {
                sess.had_telemetry_gap = true;
                out.push(DaemonToAgent::TelemetryGap {
                    session_id: Some(sid),
                    dropped_events: 1,
                    reason: GapReason::RingBufferOverflow,
                });
            }
            return;
        }

        sess.total_file_events += 1;
        sess.last_activity_ms = ev.ts_ms;
        sess.pending_files.push(ev);
        self.buffered_event_count += 1;
    }

    fn push_registry_event(
        &mut self,
        pid: u32,
        ev: NormalizedRegistryEvent,
        out: &mut Vec<DaemonToAgent>,
    ) {
        let Some(sid) = self.pid_to_session.get(&pid).cloned() else {
            return;
        };
        let Some(sess) = self.sessions.get_mut(&sid) else {
            return;
        };

        if self.buffered_event_count >= self.config.max_buffered_events {
            if !sess.had_telemetry_gap {
                sess.had_telemetry_gap = true;
                out.push(DaemonToAgent::TelemetryGap {
                    session_id: Some(sid),
                    dropped_events: 1,
                    reason: GapReason::RingBufferOverflow,
                });
            }
            return;
        }

        sess.total_registry_events += 1;
        sess.last_activity_ms = ev.ts_ms;
        sess.pending_regs.push(ev);
        self.buffered_event_count += 1;
    }

    fn drain_session_batches(
        &mut self,
        sess: &mut ActiveSessionState,
        out: &mut Vec<DaemonToAgent>,
    ) {
        if !sess.pending_files.is_empty() {
            self.buffered_event_count = self
                .buffered_event_count
                .saturating_sub(sess.pending_files.len());
            out.push(DaemonToAgent::FileActivityBatch {
                session_id: sess.session_id.clone(),
                events: std::mem::take(&mut sess.pending_files),
            });
        }
        if !sess.pending_regs.is_empty() {
            self.buffered_event_count = self
                .buffered_event_count
                .saturating_sub(sess.pending_regs.len());
            out.push(DaemonToAgent::RegistryActivityBatch {
                session_id: sess.session_id.clone(),
                events: std::mem::take(&mut sess.pending_regs),
            });
        }
    }
}

fn normalize_dos_lower(path: &str) -> String {
    path.trim()
        .trim_start_matches(r"\\?\")
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_ascii_lowercase()
}

fn path_is_under(path_lower: &str, root_lower: &str) -> bool {
    if root_lower.is_empty() {
        return false;
    }
    path_lower == root_lower || path_lower.starts_with(&format!("{root_lower}\\"))
}

fn is_non_blocking_helper_exe(dos_lower: &str) -> bool {
    let name = dos_lower.rsplit('\\').next().unwrap_or(dos_lower);
    NON_BLOCKING_HELPER_EXES.contains(&name)
}

fn is_obvious_sensor_noise(dos_lower: &str) -> bool {
    dos_lower.contains("\\windows\\")
        || dos_lower.contains("\\shadercache\\")
        || dos_lower.contains("\\gpucache\\")
        || dos_lower.contains("\\dxcache\\")
        || dos_lower.contains("\\crashpad\\")
        || dos_lower.ends_with(".log")
        || dos_lower.ends_with(".etl")
}
