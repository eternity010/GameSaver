use crate::commands::dto::ManifestInfoView;
use crate::daemon_bridge::DaemonBridgeCommand;
use crate::error::AppErrorPayload;
use crate::events::{emit_event, EVENT_DAEMON_STATUS_CHANGED};
use crate::state::{AppSettings, DaemonStatusView, DesktopAppState};
use tauri::{AppHandle, State};

#[tauri::command]
pub fn daemon_get_status(
    state: State<'_, DesktopAppState>,
) -> Result<DaemonStatusView, AppErrorPayload> {
    Ok(state.daemon_status.lock().unwrap().clone())
}

#[tauri::command]
pub fn daemon_reconnect(
    app: AppHandle,
    state: State<'_, DesktopAppState>,
) -> Result<DaemonStatusView, AppErrorPayload> {
    let reconnecting = DaemonStatusView {
        status: "reconnecting".to_string(),
        ..DaemonStatusView::default()
    };
    *state.daemon_status.lock().unwrap() = reconnecting.clone();
    emit_event(&app, EVENT_DAEMON_STATUS_CHANGED, reconnecting.clone());
    state.send_daemon_command(DaemonBridgeCommand::ReconnectNow);
    Ok(reconnecting)
}

#[tauri::command]
pub fn settings_get(
    state: State<'_, DesktopAppState>,
) -> Result<(AppSettings, ManifestInfoView), AppErrorPayload> {
    let settings = state.settings.lock().unwrap().clone();
    let m = state.engine.manifest();
    Ok((
        settings,
        ManifestInfoView {
            entry_count: m.entry_count(),
            etag: m.upstream_etag.clone(),
            compiled_at: m.compiled_at,
        },
    ))
}

#[tauri::command]
pub fn settings_update(
    state: State<'_, DesktopAppState>,
    settings: AppSettings,
) -> Result<AppSettings, AppErrorPayload> {
    state.save_settings(settings)
}
