mod diagnostics;
mod snapshot_ops;

pub use diagnostics::{SessionCandidateDigest, SessionExitDiagnostics};

use crate::error::SessionError;
use gamesaver_ipc_proto::{
    AgentToDaemon, DaemonToAgent, FileSemanticOp, NormalizedFileEvent, NormalizedRegistryEvent,
    SessionCaptureMode, WatchlistEntry,
};
use gamesaver_rule_engine::{
    CompiledFileScopeMatcher, PathResolver, ScopePathMatch, ScopeRule,
};
use gamesaver_save_vault::{
    CommitSnapshotRequest, RetentionPolicy, SnapshotKind, SnapshotSummary, Vault,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use uuid::Uuid;

const MAX_SESSION_TELEMETRY_EVENTS: usize = 16_384;

#[derive(Debug, Clone)]
pub struct HotSnapshotConfig {
    pub enabled: bool,
    /// 受保护存档写闭后的防抖等待时长（默认 5 秒）
    pub debounce_ms: i64,
    /// 持续高频写入时的最大防抖上界（默认 60 秒，防止饿死）
    pub max_debounce_ms: i64,
    /// 同一游戏两次热快照之间的最小冷却间隔（默认 60 秒）
    pub cooldown_ms: i64,
}

impl Default for HotSnapshotConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            debounce_ms: 5_000,
            max_debounce_ms: 60_000,
            cooldown_ms: 60_000,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ExitRetryConfig {
    /// 退出后遇瞬态文件锁的退避重试间隔序列（累计约 15 秒）
    pub retry_delays_ms: Vec<u64>,
    pub retention_policy: RetentionPolicy,
}

impl Default for ExitRetryConfig {
    fn default() -> Self {
        Self {
            retry_delays_ms: vec![250, 500, 1_000, 2_000, 4_000, 7_250],
            retention_policy: RetentionPolicy::default(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct LaunchOptions {
    pub extra_args: Vec<String>,
    pub pending_conflict_branches: Vec<String>,
    pub bypass_conflict_check: bool,
}

#[derive(Debug, Clone)]
pub enum LaunchOutcome {
    Started {
        session_id: String,
        pid: u32,
        pre_launch_snapshot: Option<String>,
        attach_command: AgentToDaemon,
    },
    BlockedByCloudConflict {
        game_id: String,
        conflict_branches: Vec<String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActiveSessionView {
    pub session_id: String,
    pub game_id: String,
    pub root_pid: u32,
    pub mode: SessionCaptureMode,
    pub started_at_ms: i64,
    pub last_autosave_at_ms: Option<i64>,
    pub autosave_count: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum SessionNotification {
    SessionStarted {
        session_id: String,
        game_id: String,
        pid: u32,
        mode: SessionCaptureMode,
    },
    HotSnapshotCommitted {
        game_id: String,
        snapshot: SnapshotSummary,
    },
    HotSnapshotSkippedLocked {
        game_id: String,
    },
    HotSnapshotSkippedTorn {
        game_id: String,
    },
    ExitSnapshotCommitted {
        session_id: String,
        game_id: String,
        snapshot: Option<SnapshotSummary>,
        pruned_autosaves: usize,
        diagnostics: SessionExitDiagnostics,
    },
    RuleSuggestionReady {
        game_id: String,
        suggestion_id: String,
        confidence: u8,
        scope_count: usize,
        filtered_noise_count: usize,
    },
}

pub(super) struct LiveSessionRecord {
    pub(super) session_id: String,
    pub(super) game_id: String,
    pub(super) install_root: PathBuf,
    pub(super) root_pid: u32,
    pub(super) tracked_pids: HashSet<u32>,
    pub(super) mode: SessionCaptureMode,
    pub(super) started_at_ms: i64,
    pub(super) protected_file_scopes: Vec<CompiledFileScopeMatcher>,
    pub(super) protected_registry_prefixes: Vec<String>,
    pub(super) debounce_first_dirty_ms: Option<i64>,
    pub(super) debounce_last_dirty_ms: Option<i64>,
    pub(super) last_autosave_at_ms: Option<i64>,
    pub(super) autosave_count: u32,
    pub(super) learning_files: Vec<NormalizedFileEvent>,
    pub(super) learning_regs: Vec<NormalizedRegistryEvent>,
    pub(super) adaptive_extra_files: Vec<NormalizedFileEvent>,
    pub(super) adaptive_extra_regs: Vec<NormalizedRegistryEvent>,
}

/// 从 `SessionOrchestrator` 摘出的待收尾会话任务：可在释放全局锁后执行退出重试与 GC，绝不阻塞其它游戏操作。
pub struct ExitedSessionTask {
    pub(super) session: LiveSessionRecord,
    pub(super) vault: Arc<Vault>,
    pub(super) resolver: Arc<dyn PathResolver>,
    pub(super) device_id: String,
    pub(super) exit_config: ExitRetryConfig,
}

impl ExitedSessionTask {
    pub fn session_id(&self) -> &str {
        &self.session.session_id
    }

    pub fn game_id(&self) -> &str {
        &self.session.game_id
    }
}

/// 统一会话编排器（平台内启动 & 平台外桌面/Steam 启动无差别收敛）
pub struct SessionOrchestrator {
    pub(super) vault: Arc<Vault>,
    pub(super) resolver: Arc<dyn PathResolver>,
    pub(super) device_id: String,
    pub(super) hot_config: HotSnapshotConfig,
    pub(super) exit_config: ExitRetryConfig,
    pub(super) sessions: HashMap<String, LiveSessionRecord>,
}

impl SessionOrchestrator {
    pub fn new(
        vault: Arc<Vault>,
        resolver: Arc<dyn PathResolver>,
        device_id: impl Into<String>,
        hot_config: HotSnapshotConfig,
        exit_config: ExitRetryConfig,
    ) -> Self {
        Self {
            vault,
            resolver,
            device_id: device_id.into(),
            hot_config,
            exit_config,
            sessions: HashMap::new(),
        }
    }

    /// 实时同步用户在设置页修改的热备开关、冷却时间与保留策略（无需重启应用）
    pub fn update_runtime_config(
        &mut self,
        hot_config: HotSnapshotConfig,
        retention_policy: RetentionPolicy,
        device_id: String,
    ) {
        self.hot_config = hot_config;
        self.exit_config.retention_policy = retention_policy;
        self.device_id = device_id;
    }

    pub fn find_game_by_tracked_pid(&self, pid: u32) -> Option<String> {
        self.sessions
            .values()
            .find(|s| s.root_pid == pid || s.tracked_pids.contains(&pid))
            .map(|s| s.game_id.clone())
    }

    /// Daemon 重连后为仍存活的游戏会话重新构造 `AttachGameSession`，避免失联丢失后续热备与退出检测
    pub fn build_reattach_commands<F>(&self, mut is_alive: F) -> Vec<AgentToDaemon>
    where
        F: FnMut(u32) -> bool,
    {
        let mut cmds = Vec::new();
        for sess in self.sessions.values() {
            let live_pid = if is_alive(sess.root_pid) {
                Some(sess.root_pid)
            } else {
                sess.tracked_pids.iter().copied().find(|&p| is_alive(p))
            };
            if let Some(pid) = live_pid {
                cmds.push(AgentToDaemon::AttachGameSession {
                    game_id: sess.game_id.clone(),
                    root_pid: pid,
                    mode: sess.mode,
                });
            }
        }
        cmds
    }

    /// 查询指定游戏当前是否处于活跃守护会话，并返回 `(session_id, tracked_pids)`
    pub fn active_session_pids_for_game(&self, game_id: &str) -> Option<(String, Vec<u32>)> {
        self.sessions.values().find(|s| s.game_id == game_id).map(|s| {
            let mut pids: Vec<u32> = s.tracked_pids.iter().copied().collect();
            if !pids.contains(&s.root_pid) {
                pids.push(s.root_pid);
            }
            (s.session_id.clone(), pids)
        })
    }

    /// 按 `game_id` 摘出活跃会话任务（用于用户显式触发「结束守护」逃生收尾）
    pub fn take_active_session_for_game(&mut self, game_id: &str) -> Option<ExitedSessionTask> {
        let sid = self
            .sessions
            .values()
            .find(|s| s.game_id == game_id)
            .map(|s| s.session_id.clone())?;
        self.take_exited_session(&sid)
    }

    /// 将已退出会话从活跃表中摘出为独立任务（供外层释放 orchestrator 锁后无阻塞执行 15s 锁重试与 GC）
    pub fn take_exited_session(&mut self, session_id: &str) -> Option<ExitedSessionTask> {
        self.sessions
            .remove(session_id)
            .map(|session| ExitedSessionTask {
                session,
                vault: self.vault.clone(),
                resolver: self.resolver.clone(),
                device_id: self.device_id.clone(),
                exit_config: self.exit_config.clone(),
            })
    }

    pub fn list_active_sessions(&self) -> Vec<ActiveSessionView> {
        self.sessions
            .values()
            .map(|s| ActiveSessionView {
                session_id: s.session_id.clone(),
                game_id: s.game_id.clone(),
                root_pid: s.root_pid,
                mode: s.mode,
                started_at_ms: s.started_at_ms,
                last_autosave_at_ms: s.last_autosave_at_ms,
                autosave_count: s.autosave_count,
            })
            .collect()
    }

    /// 对账活跃会话（检查整个已追踪进程树而非仅 root_pid，防止启动器转交游戏在重连时被误判退出）
    pub fn reconcile_dead_sessions<F>(
        &mut self,
        now_ms: i64,
        is_alive: F,
    ) -> Vec<(String, String, Result<Vec<SessionNotification>, SessionError>)>
    where
        F: FnMut(u32) -> bool,
    {
        let tasks = self.take_dead_sessions(is_alive);
        let mut results = Vec::new();
        for task in tasks {
            let sid = task.session_id().to_string();
            let gid = task.game_id().to_string();
            let res = Self::finalize_exited_session_detached(task, now_ms);
            results.push((sid, gid, res));
        }
        results
    }

    pub fn take_dead_sessions<F>(&mut self, mut is_alive: F) -> Vec<ExitedSessionTask>
    where
        F: FnMut(u32) -> bool,
    {
        let mut dead_sids = Vec::new();
        for sess in self.sessions.values_mut() {
            sess.tracked_pids.retain(|&p| is_alive(p));
            if sess.tracked_pids.is_empty() {
                dead_sids.push(sess.session_id.clone());
            } else if !sess.tracked_pids.contains(&sess.root_pid) {
                if let Some(&new_root) = sess.tracked_pids.iter().next() {
                    sess.root_pid = new_root;
                }
            }
        }
        let mut out = Vec::new();
        for sid in dead_sids {
            if let Some(task) = self.take_exited_session(&sid) {
                out.push(task);
            }
        }
        out
    }

    /// 根据 Vault 中全部已注册游戏动态构建下发给 Daemon 的 Watchlist
    pub fn build_watchlist(&self) -> Result<Vec<WatchlistEntry>, SessionError> {
        let games = self.vault.list_games()?;
        let mut entries = Vec::with_capacity(games.len());
        for g in games {
            if g.install_root.as_os_str().is_empty() {
                continue;
            }
            let exe_abs = g.install_root.join(&g.executable_rel);
            let active_rule = self.vault.get_active_rule(&g.game_id).ok();
            let (default_mode, protected_file_prefixes, protected_registry_prefixes) =
                match active_rule {
                    Some(rule) => {
                        let mut file_prefixes = Vec::new();
                        let mut reg_prefixes = Vec::new();
                        for scope in &rule.scopes {
                            match scope {
                                ScopeRule::File(f) => {
                                    if let Ok(resolved) = self.resolver.resolve_file_template(
                                        &f.root,
                                        &g.install_root,
                                        g.steam_id_override.as_deref(),
                                    ) {
                                        file_prefixes.push(
                                            resolved.canonical_root.to_string_lossy().into_owned(),
                                        );
                                    }
                                }
                                ScopeRule::Registry(r) => {
                                    reg_prefixes.push(r.root.clone());
                                }
                            }
                        }
                        (
                            SessionCaptureMode::GuardAndAdapt,
                            file_prefixes,
                            reg_prefixes,
                        )
                    }
                    None => (SessionCaptureMode::FullLearning, Vec::new(), Vec::new()),
                };

            entries.push(WatchlistEntry {
                game_id: g.game_id,
                executable_paths: vec![exe_abs.to_string_lossy().into_owned()],
                install_root: g.install_root.to_string_lossy().into_owned(),
                default_mode,
                protected_file_prefixes,
                protected_registry_prefixes,
            });
        }
        Ok(entries)
    }

    /// 平台内以普通用户权限启动游戏：冲突预检 → 脏档保护(pre_launch) → 普通权限 CreateProcess
    pub fn launch_game(
        &mut self,
        game_id: &str,
        opts: LaunchOptions,
    ) -> Result<LaunchOutcome, SessionError> {
        if !opts.pending_conflict_branches.is_empty() && !opts.bypass_conflict_check {
            return Ok(LaunchOutcome::BlockedByCloudConflict {
                game_id: game_id.to_string(),
                conflict_branches: opts.pending_conflict_branches,
            });
        }

        let game = self.vault.get_game(game_id)?;
        let exe_abs = game.install_root.join(&game.executable_rel);
        if !exe_abs.is_file() {
            return Err(SessionError::ExecutableNotFound(
                exe_abs.display().to_string(),
            ));
        }

        let has_rule = self.vault.get_active_rule(game_id).is_ok();
        let mut pre_launch_snapshot = None;
        if has_rule {
            if let Ok(diff) = self.vault.inspect_workspace_diff(game_id) {
                if diff.has_changes {
                    if let Some(s) = self.vault.commit_snapshot(CommitSnapshotRequest {
                        game_id: game_id.to_string(),
                        kind: SnapshotKind::PreLaunch,
                        device_id: self.device_id.clone(),
                        note: Some("启动前自动脏档保护".to_string()),
                        skip_if_unchanged: true,
                        pinned: false,
                    })? {
                        pre_launch_snapshot = Some(s.snapshot_id);
                    }
                }
            }
        }

        let child = Command::new(&exe_abs)
            .current_dir(&game.install_root)
            .args(&opts.extra_args)
            .spawn()
            .map_err(|e| SessionError::LaunchFailed(format!("{}: {e}", exe_abs.display())))?;
        let pid = child.id();
        let mode = if has_rule {
            SessionCaptureMode::GuardAndAdapt
        } else {
            SessionCaptureMode::FullLearning
        };
        let session_id = Uuid::new_v4().to_string();

        Ok(LaunchOutcome::Started {
            session_id,
            pid,
            pre_launch_snapshot,
            attach_command: AgentToDaemon::AttachGameSession {
                game_id: game_id.to_string(),
                root_pid: pid,
                mode,
            },
        })
    }

    /// 消费 Daemon 推送的事件流（平台内与外部启动统一处理）
    pub fn handle_daemon_event(
        &mut self,
        event: DaemonToAgent,
        now_ms: i64,
    ) -> Result<Vec<SessionNotification>, SessionError> {
        let mut notifications = Vec::new();
        match event {
            DaemonToAgent::GameSessionStarted {
                session_id,
                game_id,
                root_pid,
                started_at_ms,
                mode,
                ..
            } => {
                let game = self.vault.get_game(&game_id)?;
                let (protected_file_scopes, protected_registry_prefixes) =
                    self.resolve_game_scopes(&game);
                self.sessions.insert(
                    session_id.clone(),
                    LiveSessionRecord {
                        session_id: session_id.clone(),
                        game_id: game_id.clone(),
                        install_root: game.install_root,
                        root_pid,
                        tracked_pids: HashSet::from([root_pid]),
                        mode,
                        started_at_ms,
                        protected_file_scopes,
                        protected_registry_prefixes,
                        debounce_first_dirty_ms: None,
                        debounce_last_dirty_ms: None,
                        last_autosave_at_ms: None,
                        autosave_count: 0,
                        learning_files: Vec::new(),
                        learning_regs: Vec::new(),
                        adaptive_extra_files: Vec::new(),
                        adaptive_extra_regs: Vec::new(),
                    },
                );
                notifications.push(SessionNotification::SessionStarted {
                    session_id,
                    game_id,
                    pid: root_pid,
                    mode,
                });
            }
            DaemonToAgent::ProcessTreeUpdated {
                session_id,
                added_pids,
            } => {
                if let Some(sess) = self.sessions.get_mut(&session_id) {
                    for node in added_pids {
                        sess.tracked_pids.insert(node.pid);
                    }
                }
            }
            DaemonToAgent::FileActivityBatch { session_id, events } => {
                if let Some(sess) = self.sessions.get_mut(&session_id) {
                    match sess.mode {
                        SessionCaptureMode::FullLearning => {
                            let rem =
                                MAX_SESSION_TELEMETRY_EVENTS.saturating_sub(sess.learning_files.len());
                            sess.learning_files.extend(events.into_iter().take(rem));
                        }
                        SessionCaptureMode::GuardAndAdapt => {
                            for ev in events {
                                if ev.op == FileSemanticOp::Delete {
                                    continue;
                                }
                                let p = Path::new(&ev.dos_path);
                                match classify_against_scopes(p, &sess.protected_file_scopes) {
                                    ScopePathMatch::Included => {
                                        if sess.debounce_first_dirty_ms.is_none() {
                                            sess.debounce_first_dirty_ms = Some(now_ms);
                                        }
                                        sess.debounce_last_dirty_ms = Some(now_ms);
                                    }
                                    ScopePathMatch::Excluded => {
                                        // 命中规则 exclude 的日志/分析/缓存文件：既不触发热备，也不污染自适应学习
                                    }
                                    ScopePathMatch::Outside => {
                                        if sess.adaptive_extra_files.len()
                                            < MAX_SESSION_TELEMETRY_EVENTS
                                        {
                                            sess.adaptive_extra_files.push(ev);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            DaemonToAgent::RegistryActivityBatch { session_id, events } => {
                if let Some(sess) = self.sessions.get_mut(&session_id) {
                    match sess.mode {
                        SessionCaptureMode::FullLearning => {
                            let rem =
                                MAX_SESSION_TELEMETRY_EVENTS.saturating_sub(sess.learning_regs.len());
                            sess.learning_regs.extend(events.into_iter().take(rem));
                        }
                        SessionCaptureMode::GuardAndAdapt => {
                            for ev in events {
                                let key_lower = ev
                                    .template_key_path
                                    .replace('/', "\\")
                                    .trim_end_matches('\\')
                                    .to_ascii_lowercase();
                                let hits_protected = sess.protected_registry_prefixes.iter().any(|p| {
                                    key_lower == *p || key_lower.starts_with(&format!("{p}\\"))
                                });
                                if hits_protected {
                                    if sess.debounce_first_dirty_ms.is_none() {
                                        sess.debounce_first_dirty_ms = Some(now_ms);
                                    }
                                    sess.debounce_last_dirty_ms = Some(now_ms);
                                } else if sess.adaptive_extra_regs.len()
                                    < MAX_SESSION_TELEMETRY_EVENTS
                                {
                                    sess.adaptive_extra_regs.push(ev);
                                }
                            }
                        }
                    }
                }
            }
            DaemonToAgent::GameSessionExited {
                session_id,
                ended_at_ms,
                ..
            } => {
                if let Some(task) = self.take_exited_session(&session_id) {
                    notifications.extend(Self::finalize_exited_session_detached(task, ended_at_ms)?);
                }
            }
            DaemonToAgent::Welcome { .. }
            | DaemonToAgent::TelemetryGap { .. }
            | DaemonToAgent::HeartbeatAck { .. } => {}
        }
        Ok(notifications)
    }

    fn resolve_game_scopes(
        &self,
        game: &gamesaver_save_vault::GameRecord,
    ) -> (Vec<CompiledFileScopeMatcher>, Vec<String>) {
        let Ok(rule) = self.vault.get_active_rule(&game.game_id) else {
            return (Vec::new(), Vec::new());
        };
        let mut file_scopes = Vec::new();
        let mut reg_prefixes = Vec::new();
        for scope in &rule.scopes {
            match scope {
                ScopeRule::File(f) => {
                    if let Ok(r) = self.resolver.resolve_file_template(
                        &f.root,
                        &game.install_root,
                        game.steam_id_override.as_deref(),
                    ) {
                        file_scopes.push(CompiledFileScopeMatcher::new(r.canonical_root, f));
                    }
                }
                ScopeRule::Registry(r) => {
                    reg_prefixes.push(
                        r.root
                            .replace('/', "\\")
                            .trim_end_matches('\\')
                            .to_ascii_lowercase(),
                    );
                }
            }
        }
        (file_scopes, reg_prefixes)
    }
}

fn classify_against_scopes(
    abs_path: &Path,
    scopes: &[CompiledFileScopeMatcher],
) -> ScopePathMatch {
    let mut saw_excluded = false;
    for scope in scopes {
        match scope.classify_abs_path(abs_path) {
            ScopePathMatch::Included => return ScopePathMatch::Included,
            ScopePathMatch::Excluded => saw_excluded = true,
            ScopePathMatch::Outside => {}
        }
    }
    if saw_excluded {
        ScopePathMatch::Excluded
    } else {
        ScopePathMatch::Outside
    }
}
