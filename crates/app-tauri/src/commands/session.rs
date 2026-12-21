use crate::error::AppErrorPayload;
use crate::state::DesktopAppState;
use gamesaver_session_runtime::{ActiveSessionView, LaunchOptions, LaunchOutcome};
use tauri::State;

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
