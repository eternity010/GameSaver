use crate::commands::dto::ManifestInfoView;
use crate::daemon_bridge::DaemonBridgeCommand;
use crate::error::AppErrorPayload;
use crate::events::{emit_event, EVENT_DAEMON_STATUS_CHANGED};
use crate::state::{AppSettings, DaemonStatusView, DesktopAppState};
use gamesaver_body_archive_ext::{BodyArchiveService, BodyInstallReport, RemoteBodyManifest};
use gamesaver_sync_engine::VaultBodyExclusionProvider;
use std::path::PathBuf;
use std::sync::Arc;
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

// =========================================================================
// Optional Body Archive Extension Commands (ADR-007)
// =========================================================================

#[tauri::command]
pub async fn body_ext_package_game(
    state: State<'_, DesktopAppState>,
    remote_id: String,
    game_id: String,
) -> Result<RemoteBodyManifest, AppErrorPayload> {
    let game = state.vault.get_game(&game_id)?;
    let (storage, codec) = state.get_or_open_plain_remote(&remote_id)?;
    let svc = BodyArchiveService::new(
        storage,
        codec,
        Arc::new(VaultBodyExclusionProvider::new(state.vault.clone())),
    );
    Ok(svc
        .package_and_upload(
            &game.game_id,
            &game.display_name,
            &game.install_root,
            &game.executable_rel.to_string_lossy(),
        )
        .await?)
}

#[tauri::command]
pub async fn body_ext_list_remote(
    state: State<'_, DesktopAppState>,
    remote_id: String,
    game_id: String,
) -> Result<Vec<RemoteBodyManifest>, AppErrorPayload> {
    let (storage, codec) = state.get_or_open_plain_remote(&remote_id)?;
    let svc = BodyArchiveService::new(
        storage,
        codec,
        Arc::new(VaultBodyExclusionProvider::new(state.vault.clone())),
    );
    Ok(svc.list_remote_versions(&game_id).await?)
}

#[tauri::command]
pub async fn body_ext_install(
    state: State<'_, DesktopAppState>,
    remote_id: String,
    game_id: String,
    version_id: String,
    target_dir: String,
) -> Result<BodyInstallReport, AppErrorPayload> {
    let (storage, codec) = state.get_or_open_plain_remote(&remote_id)?;
    let svc = BodyArchiveService::new(
        storage,
        codec,
        Arc::new(VaultBodyExclusionProvider::new(state.vault.clone())),
    );
    Ok(svc
        .install_remote_body(&game_id, &version_id, &PathBuf::from(target_dir.trim()))
        .await?)
}
