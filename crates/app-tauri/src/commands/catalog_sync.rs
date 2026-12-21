use crate::commands::library::infer_root_and_exe_rel;
use crate::error::AppErrorPayload;
use crate::state::DesktopAppState;
use gamesaver_rule_engine::inspect_single_game_dir;
use gamesaver_sync_engine::{
    ImportCatalogGameReport, MergedRemoteCatalogGame, SyncCoordinator,
};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use tauri::State;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PublishCatalogReport {
    pub remote_id: String,
    pub published_games: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteCatalogItemView {
    pub game_id: String,
    pub display_name: String,
    pub executable_rel: String,
    pub platform_source: String,
    pub platform_app_id: Option<String>,
    pub active_branch: String,
    pub has_rule: bool,
    pub rule_source: Option<String>,
    pub from_device_name: String,
    pub updated_at: i64,
    pub local_matched_game_id: Option<String>,
    pub local_has_rule: bool,
}

fn enrich_remote_catalog_views(
    state: &DesktopAppState,
    remote_games: Vec<MergedRemoteCatalogGame>,
) -> Result<Vec<RemoteCatalogItemView>, AppErrorPayload> {
    let local_games = state.vault.list_games()?;
    let mut out = Vec::with_capacity(remote_games.len());
    for rg in remote_games {
        let local_match = local_games.iter().find(|lg| {
            lg.game_id == rg.game_id
                || (rg.platform_app_id.is_some()
                    && lg.platform_source == rg.platform_source
                    && lg.platform_app_id == rg.platform_app_id)
        });
        let local_matched_game_id = local_match.map(|g| g.game_id.clone());
        let local_has_rule = local_matched_game_id
            .as_deref()
            .map(|id| state.vault.get_active_rule(id).is_ok())
            .unwrap_or(false);
        out.push(RemoteCatalogItemView {
            game_id: rg.game_id,
            display_name: rg.display_name,
            executable_rel: rg.executable_rel,
            platform_source: rg.platform_source,
            platform_app_id: rg.platform_app_id,
            active_branch: rg.active_branch,
            has_rule: rg.has_rule,
            rule_source: rg.rule_source,
            from_device_name: rg.from_device_name,
            updated_at: rg.updated_at,
            local_matched_game_id,
            local_has_rule,
        });
    }
    Ok(out)
}

#[tauri::command]
pub async fn sync_publish_catalog(
    state: State<'_, DesktopAppState>,
    remote_id: String,
) -> Result<PublishCatalogReport, AppErrorPayload> {
    let (storage, codec) = state.get_or_open_plain_remote(&remote_id)?;
    let coord = SyncCoordinator::new(
        remote_id.clone(),
        state.vault.clone(),
        storage,
        codec,
        state.device_identity(),
    );
    let published_games = coord.publish_device_catalog().await?;
    Ok(PublishCatalogReport {
        remote_id,
        published_games,
    })
}

#[tauri::command]
pub async fn sync_list_remote_catalog(
    state: State<'_, DesktopAppState>,
    remote_id: String,
) -> Result<Vec<RemoteCatalogItemView>, AppErrorPayload> {
    let (storage, codec) = state.get_or_open_plain_remote(&remote_id)?;
    let coord = SyncCoordinator::new(
        remote_id,
        state.vault.clone(),
        storage,
        codec,
        state.device_identity(),
    );
    let remote_games = coord.list_remote_catalog().await?;
    enrich_remote_catalog_views(&state, remote_games)
}

pub async fn bind_remote_game_inner(
    state: &DesktopAppState,
    remote_id: &str,
    remote_game_id: &str,
    local_target_path: Option<&str>,
    apply_rule: bool,
    restore_saves: bool,
) -> Result<ImportCatalogGameReport, AppErrorPayload> {
    let (storage, codec) = state.get_or_open_plain_remote(remote_id)?;
    let coord = SyncCoordinator::new(
        remote_id.to_string(),
        state.vault.clone(),
        storage,
        codec,
        state.device_identity(),
    );

    let remote_games = coord.list_remote_catalog().await?;
    let remote_game = remote_games
        .into_iter()
        .find(|g| g.game_id == remote_game_id)
        .ok_or_else(|| {
            AppErrorPayload::validation(format!("云端目录中未找到游戏 `{remote_game_id}`"))
        })?;

    // 检查本机是否已有同 ID 或同平台 AppID 游戏
    let local_games = state.vault.list_games()?;
    let local_matched_id = local_games
        .iter()
        .find(|lg| {
            lg.game_id == remote_game.game_id
                || (remote_game.platform_app_id.is_some()
                    && lg.platform_source == remote_game.platform_source
                    && lg.platform_app_id == remote_game.platform_app_id)
        })
        .map(|g| g.game_id.clone());

    let (install_root, exe_rel) = match local_target_path.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => {
            let p = PathBuf::from(raw);
            if p.is_file() {
                let (root, rel) = infer_root_and_exe_rel(&p)?;
                (Some(root), Some(rel))
            } else if p.is_dir() {
                let discovered = inspect_single_game_dir(&p, None, None)?;
                let rel = discovered.map(|d| d.executable_rel);
                (Some(p), rel)
            } else {
                return Err(AppErrorPayload::validation(format!("指定路径不存在：{raw}")));
            }
        }
        None => (None, None),
    };

    let report = coord
        .import_remote_catalog_game(
            &remote_game,
            local_matched_id.as_deref(),
            install_root,
            exe_rel,
            apply_rule,
            restore_saves,
        )
        .await?;

    state.sync_daemon_watchlist();
    Ok(report)
}

#[tauri::command]
pub async fn sync_bind_remote_game(
    state: State<'_, DesktopAppState>,
    remote_id: String,
    remote_game_id: String,
    local_target_path: Option<String>,
    apply_rule: Option<bool>,
    restore_saves: Option<bool>,
) -> Result<ImportCatalogGameReport, AppErrorPayload> {
    bind_remote_game_inner(
        &state,
        &remote_id,
        &remote_game_id,
        local_target_path.as_deref(),
        apply_rule.unwrap_or(true),
        restore_saves.unwrap_or(true),
    )
    .await
}
