use crate::commands::body_transfers::{
    execute_staged_install_record, execute_staged_upload_record, now_unix_sec,
};
use crate::commands::catalog_sync::pull_missing_remote_covers_batch;
use crate::commands::covers::{find_custom_cover_path, get_cover_inner, CoverAssetView};
use crate::error::AppErrorPayload;
use crate::state::DesktopAppState;
use gamesaver_body_archive_ext::{
    BodyArchiveService, BodyInstallReport, BodyTransferDirection, BodyTransferPhase,
    BodyTransferRecord, BodyTransferStatus, RemoteBodyGameGroup, RemoteBodyManifest,
};
use gamesaver_sync_engine::VaultBodyExclusionProvider;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use tauri::{AppHandle, Manager, State};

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

pub(crate) fn enrich_store_cards(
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
    package_game_with_app(None, state, remote_id, game_id, None).await
}

pub async fn package_game_with_label_inner(
    state: &DesktopAppState,
    remote_id: &str,
    game_id: &str,
    version_label: Option<String>,
) -> Result<RemoteBodyManifest, AppErrorPayload> {
    package_game_with_app(None, state, remote_id, game_id, version_label).await
}

fn sanitize_version_label(raw: Option<String>) -> Option<String> {
    raw.and_then(|s| {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.chars().take(64).collect())
        }
    })
}

async fn package_game_with_app(
    app: Option<&AppHandle>,
    state: &DesktopAppState,
    remote_id: &str,
    game_id: &str,
    version_label: Option<String>,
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
        version_label: sanitize_version_label(version_label),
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
    version_label: Option<String>,
) -> Result<RemoteBodyManifest, AppErrorPayload> {
    package_game_with_app(Some(&app), &state, &remote_id, &game_id, version_label).await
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

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedBodyStoreDoc {
    format_version: u32,
    updated_at: i64,
    groups: Vec<RemoteBodyGameGroup>,
}

fn store_cache_path(state: &DesktopAppState, remote_id: &str) -> PathBuf {
    let mut slug: String = remote_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(40)
        .collect();
    if slug.is_empty() {
        slug.push_str("default");
    }
    let hash = blake3::hash(remote_id.as_bytes()).to_hex();
    state
        .data_root
        .join("staging")
        .join("body-store-cache")
        .join(format!("{slug}-{}.json", &hash[..8]))
}

fn load_cached_store_groups(
    state: &DesktopAppState,
    remote_id: &str,
) -> Vec<RemoteBodyGameGroup> {
    let path = store_cache_path(state, remote_id);
    let Ok(raw) = fs::read(&path) else {
        return Vec::new();
    };
    let Ok(doc) = serde_json::from_slice::<CachedBodyStoreDoc>(&raw) else {
        return Vec::new();
    };
    doc.groups
}

pub(crate) fn save_cached_store_groups(
    state: &DesktopAppState,
    remote_id: &str,
    groups: &[RemoteBodyGameGroup],
) {
    let path = store_cache_path(state, remote_id);
    let Some(parent) = path.parent() else {
        return;
    };
    if fs::create_dir_all(parent).is_err() {
        return;
    }
    let doc = CachedBodyStoreDoc {
        format_version: 1,
        updated_at: now_unix_sec(),
        groups: groups.to_vec(),
    };
    let Ok(raw) = serde_json::to_vec(&doc) else {
        return;
    };
    let tmp = path.with_extension("json.tmp");
    if fs::write(&tmp, &raw).is_ok() && fs::rename(&tmp, &path).is_err() {
        let _ = fs::write(&path, &raw);
        let _ = fs::remove_file(&tmp);
    }
}

fn remove_version_from_cached_store(
    state: &DesktopAppState,
    remote_id: &str,
    game_id: &str,
    version_id: &str,
) {
    let mut groups = load_cached_store_groups(state, remote_id);
    if groups.is_empty() {
        return;
    }
    let Some(idx) = groups.iter().position(|g| g.game_id == game_id) else {
        return;
    };
    let mut group = groups.remove(idx);
    group.versions.retain(|v| v.version_id != version_id);
    group
        .versions
        .sort_by_key(|v| std::cmp::Reverse(v.created_at));
    if let Some(latest) = group.versions.first() {
        group.display_name = latest.display_name.clone();
        group.executable_rel = latest.executable_rel.clone();
        group.latest_version_id = latest.version_id.clone();
        group.latest_archive_bytes = latest.archive_bytes;
        group.latest_total_raw_bytes = latest.total_raw_bytes;
        group.latest_file_count = latest.file_count;
        group.latest_created_at = latest.created_at;
        groups.push(group);
    }
    groups.sort_by_key(|g| std::cmp::Reverse(g.latest_created_at));
    save_cached_store_groups(state, remote_id, &groups);
}

pub fn get_cached_store_catalog_inner(
    state: &DesktopAppState,
    remote_id: &str,
) -> Vec<StoreBodyCardView> {
    let groups = load_cached_store_groups(state, remote_id);
    enrich_store_cards(state, groups)
}

#[tauri::command]
pub fn body_ext_get_cached_store(
    state: State<'_, DesktopAppState>,
    remote_id: String,
) -> Vec<StoreBodyCardView> {
    get_cached_store_catalog_inner(&state, &remote_id)
}

pub async fn list_store_catalog_inner(
    state: &DesktopAppState,
    remote_id: &str,
) -> Result<Vec<StoreBodyCardView>, AppErrorPayload> {
    list_store_catalog_with_app(None, state, remote_id, false).await
}

pub async fn list_store_catalog_with_app(
    app: Option<&AppHandle>,
    state: &DesktopAppState,
    remote_id: &str,
    force_refresh: bool,
) -> Result<Vec<StoreBodyCardView>, AppErrorPayload> {
    let (storage, codec) = state.get_or_open_plain_remote(remote_id)?;
    let svc = BodyArchiveService::new(
        storage.clone(),
        codec,
        Arc::new(VaultBodyExclusionProvider::new(state.vault.clone())),
    );
    let groups = svc.list_all_remote_bodies_fast(force_refresh).await?;
    save_cached_store_groups(state, remote_id, &groups);

    let missing_cover_ids: Vec<String> = groups
        .iter()
        .filter(|g| find_custom_cover_path(state, &g.game_id).is_none())
        .map(|g| g.game_id.clone())
        .collect();

    if !missing_cover_ids.is_empty() {
        if let Some(app_handle) = app {
            let app_bg = app_handle.clone();
            let storage_bg = storage.clone();
            tauri::async_runtime::spawn(async move {
                let st = app_bg.state::<DesktopAppState>();
                let _ = pull_missing_remote_covers_batch(
                    Some(&app_bg),
                    &st,
                    storage_bg,
                    missing_cover_ids,
                )
                .await;
            });
        } else {
            let _ =
                pull_missing_remote_covers_batch(None, state, storage, missing_cover_ids).await;
        }
    }

    Ok(enrich_store_cards(state, groups))
}

#[tauri::command]
pub async fn body_ext_list_store(
    app: AppHandle,
    state: State<'_, DesktopAppState>,
    remote_id: String,
    force_refresh: Option<bool>,
) -> Result<Vec<StoreBodyCardView>, AppErrorPayload> {
    list_store_catalog_with_app(
        Some(&app),
        &state,
        &remote_id,
        force_refresh.unwrap_or(false),
    )
    .await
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
    remove_version_from_cached_store(state, remote_id, game_id, version_id);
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
        version_label: None,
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
