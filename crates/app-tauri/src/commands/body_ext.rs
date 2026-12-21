use crate::commands::catalog_sync::{sync_local_custom_covers_up, try_pull_remote_cover};
use crate::commands::covers::{get_cover_inner, CoverAssetView};
use crate::commands::managed_library::{require_managed_library_root, safe_managed_folder_name};
use crate::error::AppErrorPayload;
use crate::state::DesktopAppState;
use gamesaver_body_archive_ext::{
    BodyArchiveService, BodyInstallReport, RemoteBodyGameGroup, RemoteBodyManifest,
};
use gamesaver_rule_engine::{PlatformSource, SaveRuleDocument};
use gamesaver_save_vault::{CommitSnapshotRequest, RegisterGameRequest, SnapshotKind};
use gamesaver_sync_engine::{SyncCoordinator, VaultBodyExclusionProvider};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;
use tauri::State;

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
    let game = state.vault.get_game(game_id)?;
    let (storage, codec) = state.get_or_open_plain_remote(remote_id)?;
    let svc = BodyArchiveService::new(
        storage.clone(),
        codec.clone(),
        Arc::new(VaultBodyExclusionProvider::new(state.vault.clone())),
    );
    let manifest = svc
        .package_and_upload(
            &game.game_id,
            &game.display_name,
            &game.install_root,
            &game.executable_rel.to_string_lossy(),
        )
        .await?;

    // 上传纯净本体后顺手发布跨机目录与自定义封面，让新机在本体商店里直接带封面与规则展示
    let coord = SyncCoordinator::new(
        remote_id.to_string(),
        state.vault.clone(),
        storage.clone(),
        codec,
        state.device_identity(),
    );
    let _ = coord.publish_device_catalog().await;
    sync_local_custom_covers_up(state, storage.as_ref()).await;
    Ok(manifest)
}

#[tauri::command]
pub async fn body_ext_package_game(
    state: State<'_, DesktopAppState>,
    remote_id: String,
    game_id: String,
) -> Result<RemoteBodyManifest, AppErrorPayload> {
    package_game_inner(&state, &remote_id, &game_id).await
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

    // 对尚未在本机缓存封面的云端游戏，尽力拉取一次云端封面让商店墙完整展示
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
    let existing_game = state.vault.get_game(game_id).ok();

    let resolved_target = match target_dir.map(str::trim).filter(|s| !s.is_empty()) {
        Some(custom) => PathBuf::from(custom),
        None => {
            if let Some(lg) = &existing_game {
                if let Ok(lib_root) = require_managed_library_root(state) {
                    if gamesaver_rule_engine::path_starts_with_ci(&lg.install_root, &lib_root) {
                        lg.install_root.clone()
                    } else {
                        lib_root.join(safe_managed_folder_name(game_id))
                    }
                } else {
                    lg.install_root.clone()
                }
            } else {
                require_managed_library_root(state)?.join(safe_managed_folder_name(game_id))
            }
        }
    };

    // 替换安装前自动保护已有工作区的未提交存档
    let mut safety_snapshot_id = None;
    if existing_game.is_some() && state.vault.get_active_rule(game_id).is_ok() {
        if let Ok(diff) = state.vault.inspect_workspace_diff(game_id) {
            if diff.has_changes {
                let device_id = state.device_identity().device_id;
                if let Some(snap) = state.vault.commit_snapshot(CommitSnapshotRequest {
                    game_id: game_id.to_string(),
                    kind: SnapshotKind::PreRestore,
                    device_id,
                    note: Some("云端本体替换安装前自动保护存档".to_string()),
                    skip_if_unchanged: true,
                    pinned: false,
                })? {
                    safety_snapshot_id = Some(snap.snapshot_id);
                }
            }
        }
    }

    let (storage, codec) = state.get_or_open_plain_remote(remote_id)?;
    let svc = BodyArchiveService::new(
        storage.clone(),
        codec.clone(),
        Arc::new(VaultBodyExclusionProvider::new(state.vault.clone())),
    );
    let versions = svc.list_remote_versions(game_id).await?;
    let manifest_meta = versions.iter().find(|v| v.version_id == version_id).cloned();

    let install = svc
        .install_remote_body(game_id, version_id, &resolved_target)
        .await?;

    let mut registered_in_library = false;
    if existing_game.is_none() {
        let display_name = manifest_meta
            .as_ref()
            .map(|m| m.display_name.clone())
            .unwrap_or_else(|| game_id.to_string());
        state.vault.register_game(RegisterGameRequest {
            game_id: game_id.to_string(),
            display_name,
            install_root: install.install_dir.clone(),
            executable_rel: PathBuf::from(&install.executable_rel),
            platform_source: PlatformSource::ManagedBody,
            platform_app_id: None,
        })?;
        registered_in_library = true;
    } else {
        let _ = state.vault.update_game_managed_location(
            game_id,
            &install.install_dir,
            "managed_body",
        );
    }

    // 尝试从云端目录自动补齐存档规则、恢复最新云端存档与云端封面
    let coord = SyncCoordinator::new(
        remote_id.to_string(),
        state.vault.clone(),
        storage.clone(),
        codec,
        state.device_identity(),
    );
    let mut rule_imported = false;
    let mut saves_restored = false;
    if let Ok(catalog) = coord.list_remote_catalog().await {
        if let Some(rc) = catalog.into_iter().find(|c| c.game_id == game_id) {
            if state.vault.get_active_rule(game_id).is_err() {
                if let Some(yaml) = &rc.rule_yaml {
                    if let Ok(mut doc) = serde_yaml::from_str::<SaveRuleDocument>(yaml) {
                        doc.game_id = game_id.to_string();
                        if state.vault.set_active_rule(game_id, doc).is_ok() {
                            rule_imported = true;
                        }
                    }
                }
            }
            if state.vault.get_active_rule(game_id).is_ok() {
                if let Ok(sync_rep) = coord.sync_game_auto(game_id, &rc.active_branch).await {
                    if matches!(
                        sync_rep.outcome,
                        gamesaver_sync_engine::SyncExecutionOutcome::PulledFastForward {
                            workspace_updated: true,
                            ..
                        }
                    ) {
                        saves_restored = true;
                    }
                }
            }
        }
    }
    try_pull_remote_cover(state, storage.as_ref(), game_id, game_id).await;
    state.sync_daemon_watchlist();

    Ok(StoreBodyInstallResult {
        install,
        registered_in_library,
        rule_imported,
        saves_restored,
        safety_snapshot_id,
    })
}

#[tauri::command]
pub async fn body_ext_install(
    state: State<'_, DesktopAppState>,
    remote_id: String,
    game_id: String,
    version_id: String,
    target_dir: Option<String>,
) -> Result<StoreBodyInstallResult, AppErrorPayload> {
    install_remote_body_inner(
        &state,
        &remote_id,
        &game_id,
        &version_id,
        target_dir.as_deref(),
    )
    .await
}
