use crate::daemon_bridge::{emit_notifications, emit_session_exit_error};
use crate::error::AppErrorPayload;
use crate::state::DesktopAppState;
use gamesaver_ipc_proto::AgentToDaemon;
use gamesaver_session_runtime::{
    ActiveSessionView, LaunchOptions, LaunchOutcome, SessionOrchestrator,
};
use std::time::{SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, State};

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[tauri::command]
pub fn session_launch_game(
    state: State<'_, DesktopAppState>,
    game_id: String,
    bypass_conflict_check: Option<bool>,
) -> Result<serde_json::Value, AppErrorPayload> {
    let conflict_branches: Vec<String> = state
        .vault
        .list_branches(&game_id)?
        .into_iter()
        .filter(|b| b.is_conflict)
        .map(|b| b.branch_name)
        .collect();

    let mut orch = state.orchestrator.lock().unwrap();
    let outcome = orch.launch_game(
        &game_id,
        LaunchOptions {
            extra_args: Vec::new(),
            pending_conflict_branches: conflict_branches,
            bypass_conflict_check: bypass_conflict_check.unwrap_or(false),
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
