use crate::commands::body_transfers::{
    execute_staged_install_record, execute_staged_upload_record, now_unix_sec,
};
use crate::commands::catalog_sync::try_pull_remote_cover;
use crate::commands::covers::{get_cover_inner, CoverAssetView};
use crate::error::AppErrorPayload;
use crate::state::DesktopAppState;
use gamesaver_body_archive_ext::{
    BodyArchiveService, BodyInstallReport, BodyTransferDirection, BodyTransferPhase,
    BodyTransferRecord, BodyTransferStatus, RemoteBodyGameGroup, RemoteBodyManifest,
};
use gamesaver_sync_engine::VaultBodyExclusionProvider;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;
use tauri::{AppHandle, State};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoreBodyCardView {
    pub game_id: String,
    pub display_name: String,
    pub executable_rel: String,
    pub latest_version_id: String,
    pub latest_archive_bytes: u64,
    pub latest_total_raw_bytes: u64,
    pub latest_file_count: usize,
    pub latest_created_at: i64,
    pub version_count: usize,
    pub versions: Vec<RemoteBodyManifest>,
    pub in_local_library: bool,
    pub local_body_present: bool,
    pub local_install_root: Option<String>,
    pub cover: Option<CoverAssetView>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoreBodyInstallResult {
    pub install: BodyInstallReport,
    pub registered_in_library: bool,
    pub rule_imported: bool,
    pub saves_restored: bool,
    pub safety_snapshot_id: Option<String>,
}

fn enrich_store_cards(
    state: &DesktopAppState,
    groups: Vec<RemoteBodyGameGroup>,
) -> Vec<StoreBodyCardView> {
    let mut out = Vec::with_capacity(groups.len());
    for g in groups {
        let local_game = state.vault.get_game(&g.game_id).ok();
        let in_local_library = local_game.is_some();
        let local_body_present = local_game
            .as_ref()
            .map(|lg| lg.install_root.join(&lg.executable_rel).is_file())
            .unwrap_or(false);
        let local_install_root = local_game
            .as_ref()
            .map(|lg| lg.install_root.to_string_lossy().into_owned());
        let cover = get_cover_inner(state, &g.game_id).ok().flatten();
        out.push(StoreBodyCardView {
            game_id: g.game_id,
            display_name: g.display_name,
            executable_rel: g.executable_rel,
            latest_version_id: g.latest_version_id,
            latest_archive_bytes: g.latest_archive_bytes,
            latest_total_raw_bytes: g.latest_total_raw_bytes,
            latest_file_count: g.latest_file_count,
            latest_created_at: g.latest_created_at,
            version_count: g.versions.len(),
            versions: g.versions,
            in_local_library,
            local_body_present,
            local_install_root,
            cover,
        });
    }
    out
}

pub async fn package_game_inner(
    state: &DesktopAppState,
    remote_id: &str,
    game_id: &str,
) -> Result<RemoteBodyManifest, AppErrorPayload> {
    package_game_with_app(None, state, remote_id, game_id).await
}

async fn package_game_with_app(
    app: Option<&AppHandle>,
    state: &DesktopAppState,
    remote_id: &str,
    game_id: &str,
) -> Result<RemoteBodyManifest, AppErrorPayload> {
    let game = state.vault.get_game(game_id)?;
    let now = now_unix_sec();
    let mut rec = BodyTransferRecord {
        transfer_id: uuid::Uuid::new_v4().to_string(),
        game_id: game.game_id.clone(),
        game_name: game.display_name.clone(),
        remote_id: remote_id.to_string(),
        direction: BodyTransferDirection::Upload,
        status: BodyTransferStatus::Queued,
        phase: BodyTransferPhase::Queued,
        stage: "正在准备排除存档并流式打包本体...".to_string(),
        percent: 1,
        done_bytes: 0,
        total_bytes: 0,
        speed_bytes_per_sec: 0,
        done_files: 0,
        total_files: 0,
        source_dir: Some(game.install_root.clone()),
        executable_rel: Some(game.executable_rel.to_string_lossy().into_owned()),
        target_dir: None,
        version_id: Some(uuid::Uuid::new_v4().to_string()),
        payload_dir: None,
        archive_path: None,
        archive_ready: false,
        archive_bytes: 0,
        total_raw_bytes: 0,
        archive_blake3: None,
        excluded_patterns: Vec::new(),
        uploaded_volumes: Vec::new(),
        multipart_resume: None,
        staging_bytes: 0,
        error_message: None,
        created_at: now,
        updated_at: now,
    };
    execute_staged_upload_record(app, state, &mut rec).await
}

#[tauri::command]
pub async fn body_ext_package_game(
    app: AppHandle,
    state: State<'_, DesktopAppState>,
    remote_id: String,
    game_id: String,
) -> Result<RemoteBodyManifest, AppErrorPayload> {
    package_game_with_app(Some(&app), &state, &remote_id, &game_id).await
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

pub async fn list_store_catalog_inner(
    state: &DesktopAppState,
    remote_id: &str,
) -> Result<Vec<StoreBodyCardView>, AppErrorPayload> {
    let (storage, codec) = state.get_or_open_plain_remote(remote_id)?;
    let svc = BodyArchiveService::new(
        storage.clone(),
        codec,
        Arc::new(VaultBodyExclusionProvider::new(state.vault.clone())),
    );
    let groups = svc.list_all_remote_bodies().await?;

    for g in &groups {
        try_pull_remote_cover(state, storage.as_ref(), &g.game_id, &g.game_id).await;
    }
    Ok(enrich_store_cards(state, groups))
}

#[tauri::command]
pub async fn body_ext_list_store(
    state: State<'_, DesktopAppState>,
    remote_id: String,
) -> Result<Vec<StoreBodyCardView>, AppErrorPayload> {
    list_store_catalog_inner(&state, &remote_id).await
}

pub async fn delete_remote_version_inner(
    state: &DesktopAppState,
    remote_id: &str,
    game_id: &str,
    version_id: &str,
) -> Result<(), AppErrorPayload> {
    let (storage, codec) = state.get_or_open_plain_remote(remote_id)?;
    let svc = BodyArchiveService::new(
        storage,
        codec,
        Arc::new(VaultBodyExclusionProvider::new(state.vault.clone())),
    );
    svc.delete_remote_version(game_id, version_id).await?;
    Ok(())
}

#[tauri::command]
pub async fn body_ext_delete_version(
    state: State<'_, DesktopAppState>,
    remote_id: String,
    game_id: String,
    version_id: String,
) -> Result<(), AppErrorPayload> {
    delete_remote_version_inner(&state, &remote_id, &game_id, &version_id).await
}

pub async fn install_remote_body_inner(
    state: &DesktopAppState,
    remote_id: &str,
    game_id: &str,
    version_id: &str,
    target_dir: Option<&str>,
) -> Result<StoreBodyInstallResult, AppErrorPayload> {
    install_remote_body_with_app(None, state, remote_id, game_id, version_id, target_dir).await
}

async fn install_remote_body_with_app(
    app: Option<&AppHandle>,
    state: &DesktopAppState,
    remote_id: &str,
    game_id: &str,
    version_id: &str,
    target_dir: Option<&str>,
) -> Result<StoreBodyInstallResult, AppErrorPayload> {
    let game_name = state
        .vault
        .get_game(game_id)
        .map(|g| g.display_name)
        .unwrap_or_else(|_| game_id.to_string());
    let custom_target = target_dir
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let now = now_unix_sec();
    let mut rec = BodyTransferRecord {
        transfer_id: uuid::Uuid::new_v4().to_string(),
        game_id: game_id.to_string(),
        game_name,
        remote_id: remote_id.to_string(),
        direction: BodyTransferDirection::Install,
        status: BodyTransferStatus::Queued,
        phase: BodyTransferPhase::Queued,
        stage: "正在连接云端并准备下载游戏本体...".to_string(),
        percent: 1,
        done_bytes: 0,
        total_bytes: 0,
        speed_bytes_per_sec: 0,
        done_files: 0,
        total_files: 0,
        source_dir: None,
        executable_rel: None,
        target_dir: custom_target,
        version_id: Some(version_id.to_string()),
        payload_dir: None,
        archive_path: None,
        archive_ready: false,
        archive_bytes: 0,
        total_raw_bytes: 0,
        archive_blake3: None,
        excluded_patterns: Vec::new(),
        uploaded_volumes: Vec::new(),
        multipart_resume: None,
        staging_bytes: 0,
        error_message: None,
        created_at: now,
        updated_at: now,
    };
    execute_staged_install_record(app, state, &mut rec).await
}

#[tauri::command]
pub async fn body_ext_install(
    app: AppHandle,
    state: State<'_, DesktopAppState>,
    remote_id: String,
    game_id: String,
    version_id: String,
    target_dir: Option<String>,
) -> Result<StoreBodyInstallResult, AppErrorPayload> {
    install_remote_body_with_app(
        Some(&app),
        &state,
        &remote_id,
        &game_id,
        &version_id,
        target_dir.as_deref(),
    )
    .await
}
