use crate::commands::covers::{
    find_custom_cover_path, get_cover_inner, resolve_cover_bytes, write_cover_bytes_unchecked,
};
use crate::commands::library::infer_root_and_exe_rel;
use crate::error::AppErrorPayload;
use crate::events::{emit_event, EVENT_COVER_UPDATED};
use crate::state::DesktopAppState;
use bytes::Bytes;
use gamesaver_rule_engine::inspect_single_game_dir;
use gamesaver_sync_engine::{
    ImportCatalogGameReport, MergedRemoteCatalogGame, PayloadCodec, RemoteStorage, SyncCoordinator,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use tauri::{AppHandle, State};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

const MAX_CLOUD_COVER_BYTES: usize = 2 * 1024 * 1024;
const CLOUD_COVER_EXTS: &[&str] = &["jpg", "png", "webp", "jpeg"];

/// 批量同步本地自定义封面到云端：仅发起 1 次 `list("gamesaver-v2/covers")` 批量比对，
/// 彻底消除按游戏数量 N 次串行 `head()`（百度网盘 N 次整目录 `list`）的往返开销。
pub(crate) async fn sync_local_custom_covers_up(
    state: &DesktopAppState,
    storage: &dyn RemoteStorage,
) {
    let Ok(games) = state.vault.list_games() else {
        return;
    };
    let mut local_covers: Vec<(String, Vec<u8>)> = Vec::new();
    for g in games {
        let Some((ext, bytes, source)) = resolve_cover_bytes(state, &g) else {
            continue;
        };
        if source != "custom" && source != "game_dir" {
            continue;
        }
        if bytes.is_empty() || bytes.len() > MAX_CLOUD_COVER_BYTES {
            continue;
        }
        local_covers.push((format!("gamesaver-v2/covers/{}.{ext}", g.game_id), bytes));
    }
    if local_covers.is_empty() {
        return;
    }

    let remote_sizes: HashMap<String, u64> = storage
        .list("gamesaver-v2/covers")
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|e| !e.is_dir)
        .map(|e| (e.path, e.size))
        .collect();

    for (remote_path, bytes) in local_covers {
        if remote_sizes.get(&remote_path).copied() == Some(bytes.len() as u64) {
            continue;
        }
        let _ = storage.write(&remote_path, Bytes::from(bytes)).await;
    }
}

/// 计算本地游戏库目录、规则与封面集合的轻量内容指纹，避免每次退出游戏存档同步都重复上传未变化的目录与封面。
pub(crate) fn compute_local_catalog_fingerprint(state: &DesktopAppState) -> Option<String> {
    let mut games = state.vault.list_games().ok()?;
    games.sort_by(|a, b| a.game_id.cmp(&b.game_id));
    let mut hasher = blake3::Hasher::new();
    for g in &games {
        hasher.update(g.game_id.as_bytes());
        hasher.update(b"\0");
        hasher.update(g.display_name.as_bytes());
        hasher.update(b"\0");
        hasher.update(g.executable_rel.to_string_lossy().as_bytes());
        hasher.update(b"\0");
        hasher.update(g.active_branch.as_bytes());
        hasher.update(b"\0");
        if let Ok(rule) = state.vault.get_active_rule(&g.game_id) {
            if let Ok(yaml) = serde_yaml::to_string(&rule) {
                hasher.update(yaml.as_bytes());
            }
        }
        hasher.update(b"\0");
        if let Some((ext, bytes, source)) = resolve_cover_bytes(state, g) {
            if source == "custom" || source == "game_dir" {
                hasher.update(ext.as_bytes());
                hasher.update(&(bytes.len() as u64).to_le_bytes());
                hasher.update(blake3::hash(&bytes).as_bytes());
            }
        }
        hasher.update(b"\n");
    }
    Some(hasher.finalize().to_hex().to_string())
}

/// 仅当本地游戏目录、规则或封面较上次发布发生变化时才执行云端目录与封面补传。
pub async fn publish_catalog_and_covers_if_changed(
    state: &DesktopAppState,
    remote_id: &str,
    storage: Arc<dyn RemoteStorage>,
    codec: Arc<dyn PayloadCodec>,
    include_covers: bool,
) -> bool {
    let fingerprint = compute_local_catalog_fingerprint(state);
    if let Some(ref fp) = fingerprint {
        if state
            .published_catalog_hashes
            .lock()
            .unwrap()
            .get(remote_id)
            == Some(fp)
        {
            return false;
        }
    }
    let coord = SyncCoordinator::new(
        remote_id.to_string(),
        state.vault.clone(),
        storage.clone(),
        codec,
        state.device_identity(),
    );
    let published = coord.publish_device_catalog().await.is_ok();
    if include_covers {
        sync_local_custom_covers_up(state, storage.as_ref()).await;
    }
    if published {
        if let Some(fp) = fingerprint {
            state
                .published_catalog_hashes
                .lock()
                .unwrap()
                .insert(remote_id.to_string(), fp);
        }
    }
    published
}

pub(crate) async fn try_pull_remote_cover(
    state: &DesktopAppState,
    storage: &dyn RemoteStorage,
    remote_game_id: &str,
    local_game_id: &str,
) {
    if find_custom_cover_path(state, local_game_id).is_some() {
        return;
    }
    for ext in CLOUD_COVER_EXTS {
        let remote_path = format!("gamesaver-v2/covers/{remote_game_id}.{ext}");
        let Ok(Some(_)) = storage.head(&remote_path).await else {
            continue;
        };
        let Ok(bytes) = storage.read(&remote_path).await else {
            continue;
        };
        if write_cover_bytes_unchecked(state, local_game_id, &bytes).is_ok() {
            return;
        }
    }
}

/// 批量并发拉取本地缺失的云端封面：
/// - 仅发起 1 次 `list("gamesaver-v2/covers")` 获取云端封面目录（取代按游戏 N×4 次串行 `head()`）；
/// - 仅下载真正缺失且云端存在的封面，使用有限并发拉取并落盘；
/// - 若提供 `AppHandle`，每拉取成功一张即推送 `cover://updated` 事件实时刷新前端卡片。
pub async fn pull_missing_remote_covers_batch(
    app: Option<&AppHandle>,
    state: &DesktopAppState,
    storage: Arc<dyn RemoteStorage>,
    game_ids: Vec<String>,
) -> usize {
    let missing: HashSet<String> = game_ids
        .into_iter()
        .filter(|gid| find_custom_cover_path(state, gid).is_none())
        .collect();
    if missing.is_empty() {
        return 0;
    }

    let entries = match storage.list("gamesaver-v2/covers").await {
        Ok(v) => v,
        Err(_) => return 0,
    };

    // 按 CLOUD_COVER_EXTS 优先级为每个缺失 game_id 选定唯一远端封面路径
    let mut best_match: HashMap<String, (usize, String)> = HashMap::new();
    for entry in entries {
        if entry.is_dir {
            continue;
        }
        let file_name = entry.path.rsplit('/').next().unwrap_or(&entry.path);
        let Some((stem, ext)) = file_name.rsplit_once('.') else {
            continue;
        };
        if !missing.contains(stem) {
            continue;
        }
        let ext_lower = ext.to_ascii_lowercase();
        let Some(priority) = CLOUD_COVER_EXTS.iter().position(|e| *e == ext_lower) else {
            continue;
        };
        match best_match.get(stem) {
            Some((existing_prio, _)) if *existing_prio <= priority => {}
            _ => {
                best_match.insert(stem.to_string(), (priority, entry.path));
            }
        }
    }

    if best_match.is_empty() {
        return 0;
    }

    let concurrency = storage.capabilities().max_concurrency.clamp(2, 3);
    let sem = Arc::new(Semaphore::new(concurrency));
    let mut join_set = JoinSet::new();

    for (gid, (_, remote_path)) in best_match {
        let st_remote = storage.clone();
        let permit_sem = sem.clone();
        join_set.spawn(async move {
            let _permit = permit_sem.acquire_owned().await.ok()?;
            let bytes = st_remote.read(&remote_path).await.ok()?;
            Some((gid, bytes))
        });
    }

    let mut pulled = 0usize;
    while let Some(res) = join_set.join_next().await {
        let Ok(Some((gid, bytes))) = res else {
            continue;
        };
        if write_cover_bytes_unchecked(state, &gid, &bytes).is_ok() {
            pulled += 1;
            let Some(app_handle) = app else {
                continue;
            };
            if let Ok(Some(cover)) = get_cover_inner(state, &gid) {
                emit_event(
                    app_handle,
                    EVENT_COVER_UPDATED,
                    serde_json::json!({
                        "gameId": gid,
                        "cover": cover,
                    }),
                );
            }
        }
    }
    pulled
}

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
    let storage_for_covers = storage.clone();
    let coord = SyncCoordinator::new(
        remote_id.clone(),
        state.vault.clone(),
        storage,
        codec,
        state.device_identity(),
    );
    let published_games = coord.publish_device_catalog().await?;
    sync_local_custom_covers_up(&state, storage_for_covers.as_ref()).await;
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
    let storage_for_covers = storage.clone();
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

    try_pull_remote_cover(
        state,
        storage_for_covers.as_ref(),
        &remote_game.game_id,
        &report.game_id,
    )
    .await;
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
