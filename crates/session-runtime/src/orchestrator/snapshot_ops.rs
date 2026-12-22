use super::{ExitedSessionTask, SessionExitDiagnostics, SessionNotification, SessionOrchestrator};
use crate::error::SessionError;
use crate::lock_check::{
    find_locking_processes, probe_file_readable_non_exclusive, FileLockProbe,
};
use gamesaver_ipc_proto::SessionCaptureMode;
use gamesaver_rule_engine::{
    merge_unique_scopes, normalize_for_compare, score_learning_session, CompiledFileScopeMatcher,
    LearningTraceSession, PathResolver,
};
use gamesaver_save_vault::{CommitSnapshotRequest, SnapshotKind, SnapshotSummary, Vault};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, UNIX_EPOCH};
use walkdir::WalkDir;

impl SessionOrchestrator {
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
            let game_id = sess.game_id.clone();
            let scopes = sess.protected_file_scopes.clone();

            // 1. 仅对受规则保护的实际存档文件做无锁探针（跳过日志/缓存等被 exclude 的噪音文件）
            let files = collect_protected_files(&scopes);
            if files
                .iter()
                .any(|p| probe_file_readable_non_exclusive(p) == FileLockProbe::Locked)
            {
                // 遇锁跳过本轮，但保留脏状态并后延防抖基准，待游戏释放锁后自动补录热备，不再永久漏备
                sess.debounce_first_dirty_ms = Some(now_ms);
                sess.debounce_last_dirty_ms = Some(now_ms);
                notifications.push(SessionNotification::HotSnapshotSkippedLocked { game_id });
                continue;
            }

            // 2. 防撕裂双元数据检查（Anti-Tearing）：仅校验真正进入快照的受保护文件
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
                // 游戏恰好在快照读写期间改写了受保护存档：回滚本次可能撕裂的快照并留待下次防抖重试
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

    /// 无锁收尾已退出会话：可在释放全局 `SessionOrchestrator` 锁后执行，避免 15s 退避重试阻塞其他游戏操作。
    pub fn finalize_exited_session_detached(
        task: ExitedSessionTask,
        ended_at_ms: i64,
    ) -> Result<Vec<SessionNotification>, SessionError> {
        let ExitedSessionTask {
            session: sess,
            vault,
            resolver,
            device_id,
            exit_config,
        } = task;
        let mut notifications = Vec::new();
        let prior_hints = build_prior_hint_roots(&vault, resolver.as_ref(), &sess.game_id, &sess.install_root);

        let duration_ms = ended_at_ms.saturating_sub(sess.started_at_ms);
        let tracked_pid_count = sess.tracked_pids.len().max(1);

        match sess.mode {
            SessionCaptureMode::FullLearning => {
                let session_id = sess.session_id.clone();
                let game_id = sess.game_id.clone();
                let raw_file_events = sess.learning_files.len();
                let raw_registry_events = sess.learning_regs.len();
                let trace = LearningTraceSession {
                    game_id: game_id.clone(),
                    install_root: sess.install_root,
                    started_at_ms: sess.started_at_ms,
                    ended_at_ms,
                    prior_hint_roots: prior_hints,
                    file_events: sess.learning_files,
                    registry_events: sess.learning_regs,
                };
                let proposal = score_learning_session(&trace, resolver.as_ref());
                let diagnostics = SessionExitDiagnostics::from_proposal(
                    SessionCaptureMode::FullLearning,
                    duration_ms,
                    tracked_pid_count,
                    raw_file_events,
                    raw_registry_events,
                    Some(&proposal),
                );
                if !proposal.suggested_rule.scopes.is_empty() {
                    let summary_json = serde_json::to_string(&proposal).unwrap_or_default();
                    let suggestion_id = vault.insert_rule_suggestion(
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
                    diagnostics,
                });
            }
            SessionCaptureMode::GuardAndAdapt => {
                // 1. 退出后指数退避校验受保护文件锁 + 前后防撕裂双检并提交正式 exit 快照；
                let skip_if_unchanged = sess.autosave_count == 0;
                let snap = commit_exit_with_lock_retry_detached(
                    &vault,
                    &device_id,
                    &exit_config.retry_delays_ms,
                    &sess.game_id,
                    &sess.protected_file_scopes,
                    skip_if_unchanged,
                )?;

                // 2. 折叠多余的 autosave 过程快照（仅保留策略允许数）
                let gc = vault.prune_and_gc(exit_config.retention_policy.clone())?;

                // 3. 持续自适应发现：安全合并进现有活跃规则后入队建议
                let raw_file_events = sess.adaptive_extra_files.len();
                let raw_registry_events = sess.adaptive_extra_regs.len();
                let mut adaptive_proposal = None;
                let mut suggestion_notif = None;
                if !sess.adaptive_extra_files.is_empty() || !sess.adaptive_extra_regs.is_empty() {
                    let trace = LearningTraceSession {
                        game_id: sess.game_id.clone(),
                        install_root: sess.install_root,
                        started_at_ms: sess.started_at_ms,
                        ended_at_ms,
                        prior_hint_roots: prior_hints,
                        file_events: sess.adaptive_extra_files,
                        registry_events: sess.adaptive_extra_regs,
                    };
                    let mut proposal = score_learning_session(&trace, resolver.as_ref());
                    if proposal.overall_confidence >= 60 && !proposal.suggested_rule.scopes.is_empty()
                    {
                        let merged_rule = if let Ok(mut existing) =
                            vault.get_active_rule(&sess.game_id)
                        {
                            let added = merge_unique_scopes(
                                &mut existing,
                                proposal.suggested_rule.scopes.clone(),
                            );
                            if added.is_empty() {
                                None
                            } else {
                                existing.notes.push(format!(
                                    "增量自适应合并：保留既有保护范围并新增 {}",
                                    added.join(", ")
                                ));
                                Some(existing)
                            }
                        } else {
                            Some(proposal.suggested_rule.clone())
                        };

                        if let Some(final_rule) = merged_rule {
                            let scope_count = final_rule.scopes.len();
                            proposal.suggested_rule = final_rule.clone();
                            let summary_json = serde_json::to_string(&proposal).unwrap_or_default();
                            let suggestion_id = vault.insert_rule_suggestion(
                                &sess.game_id,
                                &sess.session_id,
                                &final_rule,
                                &summary_json,
                            )?;
                            suggestion_notif = Some(SessionNotification::RuleSuggestionReady {
                                game_id: sess.game_id.clone(),
                                suggestion_id,
                                confidence: proposal.overall_confidence,
                                scope_count,
                                filtered_noise_count: proposal.filtered_noise_count,
                            });
                        }
                    }
                    adaptive_proposal = Some(proposal);
                }
                let diagnostics = SessionExitDiagnostics::from_proposal(
                    SessionCaptureMode::GuardAndAdapt,
                    duration_ms,
                    tracked_pid_count,
                    raw_file_events,
                    raw_registry_events,
                    adaptive_proposal.as_ref(),
                );
                notifications.push(SessionNotification::ExitSnapshotCommitted {
                    session_id: sess.session_id.clone(),
                    game_id: sess.game_id,
                    snapshot: snap,
                    pruned_autosaves: gc.pruned_snapshots,
                    diagnostics,
                });
                if let Some(sn) = suggestion_notif {
                    notifications.push(sn);
                }
            }
        }

        Ok(notifications)
    }
}

fn build_prior_hint_roots(
    vault: &Vault,
    resolver: &dyn PathResolver,
    game_id: &str,
    install_root: &std::path::Path,
) -> Vec<String> {
    let mut hints = Vec::new();
    if let Ok(rule) = vault.get_active_rule(game_id) {
        for s in &rule.scopes {
            if let gamesaver_rule_engine::ScopeRule::File(f) = s {
                hints.push(f.root.clone());
            }
        }
    }
    if let Ok(game) = vault.get_game(game_id) {
        if let Some(app_id) = game.platform_app_id.as_deref().filter(|s| !s.is_empty()) {
            hints.push(format!("<steamUserData>/<steamId>/{app_id}"));
        }
    }
    let _ = (resolver, install_root);
    hints
}

fn commit_exit_with_lock_retry_detached(
    vault: &Vault,
    device_id: &str,
    retry_delays_ms: &[u64],
    game_id: &str,
    protected_scopes: &[CompiledFileScopeMatcher],
    skip_if_unchanged: bool,
) -> Result<Option<SnapshotSummary>, SessionError> {
    let mut attempts = 0usize;
    let max_retries = retry_delays_ms.len();

    loop {
        let files = collect_protected_files(protected_scopes);
        let locked_files: Vec<PathBuf> = files
            .iter()
            .filter(|p| probe_file_readable_non_exclusive(p) == FileLockProbe::Locked)
            .cloned()
            .collect();

        if locked_files.is_empty() {
            // 退出快照同样做前后元数据防撕裂校验，防止子进程退出尾写撕裂最终存档
            let before_meta = capture_file_meta_map(&files);
            match vault.commit_snapshot(CommitSnapshotRequest {
                game_id: game_id.to_string(),
                kind: SnapshotKind::Exit,
                device_id: device_id.to_string(),
                note: None,
                skip_if_unchanged,
                pinned: false,
            }) {
                Ok(snap) => {
                    let after_files = collect_protected_files(protected_scopes);
                    let after_meta = capture_file_meta_map(&after_files);
                    if before_meta == after_meta || attempts >= max_retries {
                        return Ok(snap);
                    }
                    if let Some(torn) = snap {
                        let _ = vault.discard_head_snapshot(game_id, &torn.snapshot_id);
                    }
                }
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

        let delay_ms = retry_delays_ms[attempts];
        attempts += 1;
        if delay_ms > 0 {
            thread::sleep(Duration::from_millis(delay_ms));
        }
    }
}

fn collect_protected_files(scopes: &[CompiledFileScopeMatcher]) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for scope in scopes {
        let root = scope.canonical_root();
        if !root.is_dir() {
            continue;
        }
        let mut walk = WalkDir::new(root).follow_links(false);
        if let Some(depth) = scope.max_walk_depth() {
            walk = walk.max_depth(depth);
        }
        for entry in walk.into_iter().flatten() {
            if !entry.file_type().is_file() {
                continue;
            }
            let Ok(rel_path) = entry.path().strip_prefix(root) else {
                continue;
            };
            let rel = rel_path.to_string_lossy().replace('\\', "/");
            if scope.matches_rel_path(&rel) {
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
