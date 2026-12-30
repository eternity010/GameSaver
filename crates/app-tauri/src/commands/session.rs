use crate::commands::library::is_local_body_present;
use crate::daemon_bridge::{emit_notifications, emit_session_exit_error};
use crate::error::AppErrorPayload;
use crate::events::{emit_event, EVENT_SYNC_CONFLICT_DETECTED, EVENT_VAULT_WORKSPACE_CHANGED};
use crate::state::DesktopAppState;
use gamesaver_ipc_proto::AgentToDaemon;
use gamesaver_save_vault::{CommitSnapshotRequest, SnapshotKind};
use gamesaver_session_runtime::{
    ActiveSessionView, LaunchOptions, LaunchOutcome, SessionOrchestrator,
};
use gamesaver_sync_engine::{DagRelation, SyncCoordinator, SyncExecutionOutcome};
use serde::{Deserialize, Serialize};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, State};

const PRE_LAUNCH_INSPECT_TIMEOUT: Duration = Duration::from_secs(6);
const PRE_LAUNCH_PULL_TIMEOUT: Duration = Duration::from_secs(25);

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PreLaunchSyncSummary {
    pub status: String,
    pub remote_name: Option<String>,
    pub from_device: Option<String>,
    pub message: Option<String>,
}

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn pick_pre_launch_remote(state: &DesktopAppState) -> Option<(String, String)> {
    let remotes = state.vault.list_sync_remotes().ok()?;
    for rec in remotes.into_iter().filter(|r| r.enabled) {
        if rec.e2e_enabled {
            let unlocked = state
                .active_remotes
                .lock()
                .unwrap()
                .get(&rec.remote_id)
                .map(|c| c.e2e_unlocked)
                .unwrap_or(false);
            if !unlocked {
                continue;
            }
        }
        return Some((rec.remote_id, rec.name));
    }
    None
}

/// 启动游戏前轻量云端预同步（Steam 云风格）：
/// - `UpToDate` / `Ahead`：不阻塞启动，直接放行；
/// - `Behind`：若本地有未提交脏档则先打 `pre_launch` 保护再合并（转为冲突拦截），若本地干净则快进拉取并自动应用最新存档；
/// - `Diverged`：拉取并物化冲突分支后拦截启动，交由用户双栏裁决，防止带着旧档游玩制造二次分叉；
/// - 断网或超时：绝不阻塞离线游玩，回退为 `offline_skipped` 立即启动。
pub async fn run_pre_launch_cloud_sync(
    app: Option<&AppHandle>,
    state: &DesktopAppState,
    game_id: &str,
) -> (PreLaunchSyncSummary, Option<Vec<String>>) {
    if !state.settings.lock().unwrap().auto_sync_before_launch {
        return (
            PreLaunchSyncSummary {
                status: "skipped".to_string(),
                remote_name: None,
                from_device: None,
                message: None,
            },
            None,
        );
    }

    let Ok(game) = state.vault.get_game(game_id) else {
        return (
            PreLaunchSyncSummary {
                status: "skipped".to_string(),
                remote_name: None,
                from_device: None,
                message: None,
            },
            None,
        );
    };
    if !is_local_body_present(&game) || state.vault.get_active_rule(game_id).is_err() {
        return (
            PreLaunchSyncSummary {
                status: "skipped".to_string(),
                remote_name: None,
                from_device: None,
                message: None,
            },
            None,
        );
    }

    let Some((remote_id, remote_name)) = pick_pre_launch_remote(state) else {
        return (
            PreLaunchSyncSummary {
                status: "skipped".to_string(),
                remote_name: None,
                from_device: None,
                message: None,
            },
            None,
        );
    };

    let Ok((storage, codec)) = state.get_or_open_plain_remote(&remote_id) else {
        return (
            PreLaunchSyncSummary {
                status: "offline_skipped".to_string(),
                remote_name: Some(remote_name),
                from_device: None,
                message: Some("远端存储尚未就绪，已按本地存档启动".to_string()),
            },
            None,
        );
    };

    let _game_lock = state.lock_game_op_async(game_id).await;
    let coord = SyncCoordinator::new(
        remote_id.clone(),
        state.vault.clone(),
        storage,
        codec,
        state.device_identity(),
    );

    let inspect_res = tokio::time::timeout(
        PRE_LAUNCH_INSPECT_TIMEOUT,
        coord.inspect_sync_status(game_id, &game.active_branch),
    )
    .await;

    let status_report = match inspect_res {
        Ok(Ok(rep)) => rep,
        Ok(Err(err)) => {
            return (
                PreLaunchSyncSummary {
                    status: "offline_skipped".to_string(),
                    remote_name: Some(remote_name),
                    from_device: None,
                    message: Some(format!("云端检查失败（{err}），已按本地存档离线启动")),
                },
                None,
            );
        }
        Err(_) => {
            return (
                PreLaunchSyncSummary {
                    status: "offline_skipped".to_string(),
                    remote_name: Some(remote_name),
                    from_device: None,
                    message: Some("云端检查超时，已按本地存档离线启动".to_string()),
                },
                None,
            );
        }
    };

    match status_report.relation {
        DagRelation::UpToDate => (
            PreLaunchSyncSummary {
                status: "up_to_date".to_string(),
                remote_name: Some(remote_name),
                from_device: None,
                message: None,
            },
            None,
        ),
        DagRelation::Ahead { .. } => (
            PreLaunchSyncSummary {
                status: "local_ahead".to_string(),
                remote_name: Some(remote_name),
                from_device: None,
                message: None,
            },
            None,
        ),
        DagRelation::Behind { from_device, .. } => {
            // 若本机磁盘存在未提交的本地进度改动，先转为本地快照使之安全进入分叉裁决，绝不静默覆盖
            if state
                .vault
                .inspect_workspace_diff(game_id)
                .map(|d| d.has_changes)
                .unwrap_or(false)
            {
                let device_id = state.device_identity().device_id;
                let _ = state.vault.commit_snapshot(CommitSnapshotRequest {
                    game_id: game_id.to_string(),
                    kind: SnapshotKind::PreLaunch,
                    device_id,
                    note: Some("启动前检测到云端与本机均有改动，自动保留本地进度".to_string()),
                    skip_if_unchanged: true,
                    pinned: false,
                });
            }

            match tokio::time::timeout(
                PRE_LAUNCH_PULL_TIMEOUT,
                coord.sync_game_auto(game_id, &game.active_branch),
            )
            .await
            {
                Ok(Ok(exec)) => match exec.outcome {
                    SyncExecutionOutcome::PulledFastForward {
                        tip_snapshot_id,
                        workspace_updated: true,
                        ..
                    } => {
                        if let Some(a) = app {
                            emit_event(
                                a,
                                EVENT_VAULT_WORKSPACE_CHANGED,
                                serde_json::json!({
                                    "gameId": game_id,
                                    "headSnapshotId": tip_snapshot_id,
                                    "activeBranch": game.active_branch,
                                }),
                            );
                        }
                        (
                            PreLaunchSyncSummary {
                                status: "pulled".to_string(),
                                remote_name: Some(remote_name),
                                from_device: Some(from_device),
                                message: None,
                            },
                            None,
                        )
                    }
                    SyncExecutionOutcome::ConflictPreserved {
                        conflict_branches, ..
                    } => {
                        if let Some(a) = app {
                            if let Some(cb) = conflict_branches.first() {
                                emit_event(
                                    a,
                                    EVENT_SYNC_CONFLICT_DETECTED,
                                    serde_json::json!({
                                        "gameId": game_id,
                                        "localBranch": game.active_branch,
                                        "conflictBranch": cb,
                                    }),
                                );
                            }
                        }
                        (
                            PreLaunchSyncSummary {
                                status: "conflict".to_string(),
                                remote_name: Some(remote_name),
                                from_device: Some(from_device),
                                message: Some("检测到本地与云端均存在新进度，请先裁决冲突后再启动".to_string()),
                            },
                            Some(conflict_branches),
                        )
                    }
                    _ => (
                        PreLaunchSyncSummary {
                            status: "up_to_date".to_string(),
                            remote_name: Some(remote_name),
                            from_device: None,
                            message: None,
                        },
                        None,
                    ),
                },
                Ok(Err(err)) => (
                    PreLaunchSyncSummary {
                        status: "offline_skipped".to_string(),
                        remote_name: Some(remote_name),
                        from_device: Some(from_device),
                        message: Some(format!("拉取云端新档失败（{err}），已按本地存档启动")),
                    },
                    None,
                ),
                Err(_) => (
                    PreLaunchSyncSummary {
                        status: "offline_skipped".to_string(),
                        remote_name: Some(remote_name),
                        from_device: Some(from_device),
                        message: Some("拉取云端新档超时，已按本地存档启动".to_string()),
                    },
                    None,
                ),
            }
        }
        DagRelation::Diverged { .. } => {
            match tokio::time::timeout(
                PRE_LAUNCH_PULL_TIMEOUT,
                coord.sync_game_auto(game_id, &game.active_branch),
            )
            .await
            {
                Ok(Ok(exec)) => {
                    if let SyncExecutionOutcome::ConflictPreserved {
                        conflict_branches, ..
                    } = exec.outcome
                    {
                        if let Some(a) = app {
                            if let Some(cb) = conflict_branches.first() {
                                emit_event(
                                    a,
                                    EVENT_SYNC_CONFLICT_DETECTED,
                                    serde_json::json!({
                                        "gameId": game_id,
                                        "localBranch": game.active_branch,
                                        "conflictBranch": cb,
                                    }),
                                );
                            }
                        }
                        return (
                            PreLaunchSyncSummary {
                                status: "conflict".to_string(),
                                remote_name: Some(remote_name),
                                from_device: None,
                                message: Some("检测到多端存档分叉，请先裁决冲突后再启动".to_string()),
                            },
                            Some(conflict_branches),
                        );
                    }
                    (
                        PreLaunchSyncSummary {
                            status: "up_to_date".to_string(),
                            remote_name: Some(remote_name),
                            from_device: None,
                            message: None,
                        },
                        None,
                    )
                }
                _ => (
                    PreLaunchSyncSummary {
                        status: "offline_skipped".to_string(),
                        remote_name: Some(remote_name),
                        from_device: None,
                        message: Some("云端分叉同步未完成，已按本地存档启动".to_string()),
                    },
                    None,
                ),
            }
        }
    }
}

pub async fn launch_game_inner(
    app: Option<&AppHandle>,
    state: &DesktopAppState,
    game_id: &str,
    bypass_conflict_check: bool,
) -> Result<serde_json::Value, AppErrorPayload> {
    let pre_launch_sync = if !bypass_conflict_check {
        let (summary, blocked_conflicts) = run_pre_launch_cloud_sync(app, state, game_id).await;
        if let Some(branches) = blocked_conflicts.filter(|b| !b.is_empty()) {
            return Ok(serde_json::json!({
                "kind": "blocked_by_cloud_conflict",
                "gameId": game_id,
                "conflictBranches": branches,
            }));
        }
        Some(summary)
    } else {
        None
    };

    let conflict_branches: Vec<String> = state
        .vault
        .list_branches(game_id)?
        .into_iter()
        .filter(|b| b.is_conflict)
        .map(|b| b.branch_name)
        .collect();

    let mut orch = state.orchestrator.lock().unwrap();
    let outcome = orch.launch_game(
        game_id,
        LaunchOptions {
            extra_args: Vec::new(),
            pending_conflict_branches: conflict_branches,
            bypass_conflict_check,
        },
    )?;

    match outcome {
        LaunchOutcome::Started {
            session_id,
            pid,
            pre_launch_snapshot,
            attach_command,
        } => {
            state.send_daemon_message(attach_command);
            Ok(serde_json::json!({
                "kind": "started",
                "sessionId": session_id,
                "pid": pid,
                "preLaunchSnapshot": pre_launch_snapshot,
                "preLaunchSync": pre_launch_sync,
            }))
        }
        LaunchOutcome::BlockedByCloudConflict {
            game_id,
            conflict_branches,
        } => Ok(serde_json::json!({
            "kind": "blocked_by_cloud_conflict",
            "gameId": game_id,
            "conflictBranches": conflict_branches,
        })),
    }
}

#[tauri::command]
pub async fn session_launch_game(
    app: AppHandle,
    state: State<'_, DesktopAppState>,
    game_id: String,
    bypass_conflict_check: Option<bool>,
) -> Result<serde_json::Value, AppErrorPayload> {
    launch_game_inner(
        Some(&app),
        &state,
        &game_id,
        bypass_conflict_check.unwrap_or(false),
    )
    .await
}

#[tauri::command]
pub fn session_list_active(
    state: State<'_, DesktopAppState>,
) -> Result<Vec<ActiveSessionView>, AppErrorPayload> {
    Ok(state.orchestrator.lock().unwrap().list_active_sessions())
}

/// 强制结束指定游戏的守护会话（逃生通道）：立即通知 Daemon 停止该会话并在本端幂等收尾，
/// 防止宽限态或外部异常导致界面长期卡在「运行守护中」。
pub fn force_stop_session_inner(
    app: Option<&AppHandle>,
    state: &DesktopAppState,
    game_id: &str,
) -> Result<bool, AppErrorPayload> {
    let detached = state
        .orchestrator
        .lock()
        .unwrap()
        .take_active_session_for_game(game_id);
    let Some(task) = detached else {
        return Ok(false);
    };
    let sid = task.session_id().to_string();
    let gid = task.game_id().to_string();
    state.send_daemon_message(AgentToDaemon::FlushAndStopLearning {
        session_id: sid.clone(),
    });
    match SessionOrchestrator::finalize_exited_session_detached(task, now_unix_ms()) {
        Ok(notifs) => {
            if let Some(a) = app {
                emit_notifications(a, notifs);
            }
            Ok(true)
        }
        Err(err) => {
            if let Some(a) = app {
                emit_session_exit_error(a, sid, gid, err.to_string());
            }
            Err(err.into())
        }
    }
}

#[tauri::command]
pub fn session_force_stop(
    app: AppHandle,
    state: State<'_, DesktopAppState>,
    game_id: String,
) -> Result<bool, AppErrorPayload> {
    force_stop_session_inner(Some(&app), &state, &game_id)
}
