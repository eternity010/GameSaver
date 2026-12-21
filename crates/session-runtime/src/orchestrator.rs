use crate::error::SessionError;
use crate::lock_check::{
    find_locking_processes, probe_file_readable_non_exclusive, FileLockProbe,
};
use gamesaver_ipc_proto::{
    AgentToDaemon, DaemonToAgent, FileSemanticOp, NormalizedFileEvent, NormalizedRegistryEvent,
    SessionCaptureMode, WatchlistEntry,
};
use gamesaver_rule_engine::{
    normalize_for_compare, path_starts_with_ci, score_learning_session, LearningTraceSession,
    PathResolver, ScopeRule,
};
use gamesaver_save_vault::{
    CommitSnapshotRequest, RetentionPolicy, SnapshotKind, SnapshotSummary, Vault,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, UNIX_EPOCH};
use uuid::Uuid;
use walkdir::WalkDir;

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
    },
    RuleSuggestionReady {
        game_id: String,
        suggestion_id: String,
        confidence: u8,
        scope_count: usize,
        filtered_noise_count: usize,
    },
}

struct LiveSessionRecord {
    session_id: String,
    game_id: String,
    install_root: PathBuf,
    root_pid: u32,
    mode: SessionCaptureMode,
    started_at_ms: i64,
    protected_file_roots: Vec<PathBuf>,
    debounce_first_dirty_ms: Option<i64>,
    debounce_last_dirty_ms: Option<i64>,
    last_autosave_at_ms: Option<i64>,
    autosave_count: u32,
    learning_files: Vec<NormalizedFileEvent>,
    learning_regs: Vec<NormalizedRegistryEvent>,
    adaptive_extra_files: Vec<NormalizedFileEvent>,
    adaptive_extra_regs: Vec<NormalizedRegistryEvent>,
}

/// 统一会话编排器（平台内启动 & 平台外桌面/Steam 启动无差别收敛）
pub struct SessionOrchestrator {
    vault: Arc<Vault>,
    resolver: Arc<dyn PathResolver>,
    device_id: String,
    hot_config: HotSnapshotConfig,
    exit_config: ExitRetryConfig,
    sessions: HashMap<String, LiveSessionRecord>,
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

    /// 对账活跃会话（用于 Daemon 重连后清理在断线期间已退出的孤儿会话，防止 UI 永久滞留「守护运行中」）
    pub fn reconcile_dead_sessions<F>(
        &mut self,
        now_ms: i64,
        mut is_alive: F,
    ) -> Vec<(String, String, Result<Vec<SessionNotification>, SessionError>)>
    where
        F: FnMut(u32) -> bool,
    {
        let dead_sids: Vec<String> = self
            .sessions
            .values()
            .filter(|s| !is_alive(s.root_pid))
            .map(|s| s.session_id.clone())
            .collect();

        let mut results = Vec::new();
        for sid in dead_sids {
            if let Some(sess) = self.sessions.remove(&sid) {
                let game_id = sess.game_id.clone();
                let res = self.finalize_exited_session(sess, now_ms);
                results.push((sid, game_id, res));
            }
        }
        results
    }

    /// 根据 Vault 中全部已注册游戏动态构建下发给 Daemon 的 Watchlist
    pub fn build_watchlist(&self) -> Result<Vec<WatchlistEntry>, SessionError> {
        let games = self.vault.list_games()?;
        let mut entries = Vec::with_capacity(games.len());
        for g in games {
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
                let protected_file_roots = self.resolve_game_file_roots(&game);
                self.sessions.insert(
                    session_id.clone(),
                    LiveSessionRecord {
                        session_id: session_id.clone(),
                        game_id: game_id.clone(),
                        install_root: game.install_root,
                        root_pid,
                        mode,
                        started_at_ms,
                        protected_file_roots,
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
            DaemonToAgent::FileActivityBatch { session_id, events } => {
                if let Some(sess) = self.sessions.get_mut(&session_id) {
                    match sess.mode {
                        SessionCaptureMode::FullLearning => {
                            sess.learning_files.extend(events);
                        }
                        SessionCaptureMode::GuardAndAdapt => {
                            for ev in events {
                                if ev.op == FileSemanticOp::Delete {
                                    continue;
                                }
                                let p = Path::new(&ev.dos_path);
                                let in_protected = sess
                                    .protected_file_roots
                                    .iter()
                                    .any(|root| path_starts_with_ci(p, root));
                                if in_protected {
                                    if sess.debounce_first_dirty_ms.is_none() {
                                        sess.debounce_first_dirty_ms = Some(now_ms);
                                    }
                                    sess.debounce_last_dirty_ms = Some(now_ms);
                                } else {
                                    sess.adaptive_extra_files.push(ev);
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
                            sess.learning_regs.extend(events);
                        }
                        SessionCaptureMode::GuardAndAdapt => {
                            sess.adaptive_extra_regs.extend(events);
                        }
                    }
                }
            }
            DaemonToAgent::GameSessionExited {
                session_id,
                ended_at_ms,
                ..
            } => {
                if let Some(sess) = self.sessions.remove(&session_id) {
                    notifications.extend(self.finalize_exited_session(sess, ended_at_ms)?);
                }
            }
            DaemonToAgent::Welcome { .. }
            | DaemonToAgent::ProcessTreeUpdated { .. }
            | DaemonToAgent::TelemetryGap { .. }
            | DaemonToAgent::HeartbeatAck { .. } => {}
        }
        Ok(notifications)
    }

    /// 驱动游戏中无锁静默热快照（5s 防抖 + 60s 最大防抖上界 + 60s 冷却 + 无锁探针 + 防撕裂双检）
    pub fn poll_hot_snapshots(
        &mut self,
        now_ms: i64,
    ) -> Result<Vec<SessionNotification>, SessionError> {
        if !self.hot_config.enabled {
            return Ok(Vec::new());
        }
        let mut notifications = Vec::new();
        let ready_session_ids: Vec<String> = self
            .sessions
            .values()
            .filter(|sess| {
                if sess.mode != SessionCaptureMode::GuardAndAdapt {
                    return false;
                }
                let (Some(first_ms), Some(last_ms)) =
                    (sess.debounce_first_dirty_ms, sess.debounce_last_dirty_ms)
                else {
                    return false;
                };
                if let Some(last_auto) = sess.last_autosave_at_ms {
                    if now_ms - last_auto < self.hot_config.cooldown_ms {
                        return false;
                    }
                }
                let quiet_enough = now_ms - last_ms >= self.hot_config.debounce_ms;
                let hit_ceiling = now_ms - first_ms >= self.hot_config.max_debounce_ms;
                quiet_enough || hit_ceiling
            })
            .map(|s| s.session_id.clone())
            .collect();

        for sid in ready_session_ids {
            let Some(sess) = self.sessions.get_mut(&sid) else {
                continue;
            };
            // 先清除本次防抖标记（若本次因锁或撕裂跳过，可等待下一次写入或重置防抖）
            let game_id = sess.game_id.clone();
            let roots = sess.protected_file_roots.clone();

            // 1. 无锁探针：任一受保护文件被游戏独占锁死 -> 静默跳过（不弹报错、不碰 VSS）
            let files = collect_existing_files(&roots);
            if files
                .iter()
                .any(|p| probe_file_readable_non_exclusive(p) == FileLockProbe::Locked)
            {
                sess.debounce_first_dirty_ms = None;
                sess.debounce_last_dirty_ms = None;
                notifications.push(SessionNotification::HotSnapshotSkippedLocked { game_id });
                continue;
            }

            // 2. 防撕裂双元数据检查（Anti-Tearing）：快照前后校验 (size, mtime)
            let before_meta = capture_file_meta_map(&files);
            let commit_res = self.vault.commit_snapshot(CommitSnapshotRequest {
                game_id: game_id.clone(),
                kind: SnapshotKind::Autosave,
                device_id: self.device_id.clone(),
                note: Some("游戏中自动热备".to_string()),
                skip_if_unchanged: true,
                pinned: false,
            });
            let after_meta = capture_file_meta_map(&files);

            sess.debounce_first_dirty_ms = None;
            sess.debounce_last_dirty_ms = None;

            if before_meta != after_meta {
                // 游戏恰好在快照读写期间改写了文件：先回滚本次可能撕裂的快照，避免污染时间线与计数
                if let Ok(Some(torn_snap)) = commit_res {
                    let _ = self
                        .vault
                        .discard_head_snapshot(&game_id, &torn_snap.snapshot_id);
                }
                sess.debounce_first_dirty_ms = Some(now_ms);
                sess.debounce_last_dirty_ms = Some(now_ms);
                notifications.push(SessionNotification::HotSnapshotSkippedTorn { game_id });
                continue;
            }

            if let Ok(Some(snap)) = commit_res {
                sess.last_autosave_at_ms = Some(now_ms);
                sess.autosave_count += 1;
                notifications.push(SessionNotification::HotSnapshotCommitted {
                    game_id,
                    snapshot: snap,
                });
            }
        }

        Ok(notifications)
    }

    fn finalize_exited_session(
        &mut self,
        sess: LiveSessionRecord,
        ended_at_ms: i64,
    ) -> Result<Vec<SessionNotification>, SessionError> {
        let mut notifications = Vec::new();

        match sess.mode {
            SessionCaptureMode::FullLearning => {
                let session_id = sess.session_id.clone();
                let game_id = sess.game_id.clone();
                let trace = LearningTraceSession {
                    game_id: game_id.clone(),
                    install_root: sess.install_root,
                    started_at_ms: sess.started_at_ms,
                    ended_at_ms,
                    prior_hint_roots: Vec::new(),
                    file_events: sess.learning_files,
                    registry_events: sess.learning_regs,
                };
                let proposal = score_learning_session(&trace, self.resolver.as_ref());
                if !proposal.suggested_rule.scopes.is_empty() {
                    let summary_json = serde_json::to_string(&proposal).unwrap_or_default();
                    let suggestion_id = self.vault.insert_rule_suggestion(
                        &game_id,
                        &session_id,
                        &proposal.suggested_rule,
                        &summary_json,
                    )?;
                    notifications.push(SessionNotification::RuleSuggestionReady {
                        game_id: game_id.clone(),
                        suggestion_id,
                        confidence: proposal.overall_confidence,
                        scope_count: proposal.suggested_rule.scopes.len(),
                        filtered_noise_count: proposal.filtered_noise_count,
                    });
                }
                notifications.push(SessionNotification::ExitSnapshotCommitted {
                    session_id,
                    game_id,
                    snapshot: None,
                    pruned_autosaves: 0,
                });
            }
            SessionCaptureMode::GuardAndAdapt => {
                // 1. 退出后指数退避校验文件锁并提交正式 exit 快照；
                //    若局内曾产生自动热备，强制晋升一条正式 exit 快照（CAS 零额外对象占用），
                //    使最终进度清晰展示于时间线顶层并让下方 GC 折叠局内热备。
                let skip_if_unchanged = sess.autosave_count == 0;
                let snap = self.commit_exit_with_lock_retry(
                    &sess.game_id,
                    &sess.protected_file_roots,
                    skip_if_unchanged,
                )?;

                // 2. 折叠多余的 autosave 过程快照（仅保留策略允许数）
                let gc = self
                    .vault
                    .prune_and_gc(self.exit_config.retention_policy.clone())?;
                notifications.push(SessionNotification::ExitSnapshotCommitted {
                    session_id: sess.session_id.clone(),
                    game_id: sess.game_id.clone(),
                    snapshot: snap,
                    pruned_autosaves: gc.pruned_snapshots,
                });

                // 3. 持续自适应发现：若受保护范围之外也出现了高置信新存档（如新 DLC 目录），入队建议
                if !sess.adaptive_extra_files.is_empty() || !sess.adaptive_extra_regs.is_empty() {
                    let trace = LearningTraceSession {
                        game_id: sess.game_id.clone(),
                        install_root: sess.install_root,
                        started_at_ms: sess.started_at_ms,
                        ended_at_ms,
                        prior_hint_roots: Vec::new(),
                        file_events: sess.adaptive_extra_files,
                        registry_events: sess.adaptive_extra_regs,
                    };
                    let proposal = score_learning_session(&trace, self.resolver.as_ref());
                    if proposal.overall_confidence >= 60 && !proposal.suggested_rule.scopes.is_empty()
                    {
                        let summary_json = serde_json::to_string(&proposal).unwrap_or_default();
                        let suggestion_id = self.vault.insert_rule_suggestion(
                            &sess.game_id,
                            &sess.session_id,
                            &proposal.suggested_rule,
                            &summary_json,
                        )?;
                        notifications.push(SessionNotification::RuleSuggestionReady {
                            game_id: sess.game_id,
                            suggestion_id,
                            confidence: proposal.overall_confidence,
                            scope_count: proposal.suggested_rule.scopes.len(),
                            filtered_noise_count: proposal.filtered_noise_count,
                        });
                    }
                }
            }
        }

        Ok(notifications)
    }

    fn commit_exit_with_lock_retry(
        &self,
        game_id: &str,
        protected_roots: &[PathBuf],
        skip_if_unchanged: bool,
    ) -> Result<Option<SnapshotSummary>, SessionError> {
        let mut attempts = 0usize;
        let max_retries = self.exit_config.retry_delays_ms.len();

        loop {
            let files = collect_existing_files(protected_roots);
            let locked_files: Vec<PathBuf> = files
                .into_iter()
                .filter(|p| probe_file_readable_non_exclusive(p) == FileLockProbe::Locked)
                .collect();

            if locked_files.is_empty() {
                match self.vault.commit_snapshot(CommitSnapshotRequest {
                    game_id: game_id.to_string(),
                    kind: SnapshotKind::Exit,
                    device_id: self.device_id.clone(),
                    note: None,
                    skip_if_unchanged,
                    pinned: false,
                }) {
                    Ok(snap) => return Ok(snap),
                    Err(e) if attempts < max_retries => {
                        let _ = e;
                    }
                    Err(e) => return Err(SessionError::Vault(e)),
                }
            }

            if attempts >= max_retries {
                let holders = find_locking_processes(&locked_files);
                let holder_desc = if holders.is_empty() {
                    locked_files
                        .iter()
                        .map(|p| p.display().to_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                } else {
                    holders
                        .into_iter()
                        .map(|h| format!("{} (PID {})", h.app_name, h.pid))
                        .collect::<Vec<_>>()
                        .join(", ")
                };
                return Err(SessionError::FilesPersistentlyLocked {
                    holders: holder_desc,
                });
            }

            let delay_ms = self.exit_config.retry_delays_ms[attempts];
            attempts += 1;
            if delay_ms > 0 {
                thread::sleep(Duration::from_millis(delay_ms));
            }
        }
    }

    fn resolve_game_file_roots(&self, game: &gamesaver_save_vault::GameRecord) -> Vec<PathBuf> {
        let Ok(rule) = self.vault.get_active_rule(&game.game_id) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for scope in &rule.scopes {
            if let ScopeRule::File(f) = scope {
                if let Ok(r) = self.resolver.resolve_file_template(
                    &f.root,
                    &game.install_root,
                    game.steam_id_override.as_deref(),
                ) {
                    out.push(r.canonical_root);
                }
            }
        }
        out
    }
}

fn collect_existing_files(roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for root in roots {
        if !root.is_dir() {
            continue;
        }
        for entry in WalkDir::new(root).follow_links(false).into_iter().flatten() {
            if entry.file_type().is_file() {
                files.push(entry.path().to_path_buf());
            }
        }
    }
    files.sort_by_key(|p| normalize_for_compare(p));
    files
}

fn capture_file_meta_map(files: &[PathBuf]) -> BTreeMap<String, (u64, u128)> {
    let mut map = BTreeMap::new();
    for path in files {
        if let Ok(meta) = fs::metadata(path) {
            let mtime_nanos = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            map.insert(normalize_for_compare(path), (meta.len(), mtime_nanos));
        }
    }
    map
}
