use crate::commands::body_ext::{
    enrich_store_cards, save_cached_store_groups, StoreBodyCardView,
};
use crate::commands::catalog_sync::pull_missing_remote_covers_batch;
use crate::commands::covers::find_custom_cover_path;
use crate::commands::managed_library::safe_managed_folder_name;
use crate::error::AppErrorPayload;
use crate::events::{emit_event, EVENT_VAULT_WORKSPACE_CHANGED};
use crate::state::DesktopAppState;
use gamesaver_body_archive_ext::{BodyArchiveService, RemoteBodyGameGroup};
use gamesaver_rule_engine::{inspect_single_game_dir, PlatformSource, SaveRuleDocument};
use gamesaver_save_vault::RegisterGameRequest;
use gamesaver_sync_engine::{
    MergedRemoteCatalogGame, SyncCoordinator, VaultBodyExclusionProvider,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tauri::{AppHandle, Manager, State};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudHydrateReport {
    pub remote_id: String,
    pub total_cloud_games: usize,
    pub newly_registered: usize,
    pub steam_auto_matched: usize,
    pub rules_imported: usize,
    pub covers_queued: usize,
    pub body_games_count: usize,
    pub total_cloud_body_bytes: u64,
    pub store_cards: Vec<StoreBodyCardView>,
}

fn parse_platform_source(raw: &str) -> PlatformSource {
    match raw {
        "steam" => PlatformSource::Steam,
        "epic" => PlatformSource::Epic,
        "gog" => PlatformSource::Gog,
        "managed_body" => PlatformSource::ManagedBody,
        _ => PlatformSource::Local,
    }
}

/// 解析本机所有 Steam `steamapps` 目录（优先读取 Windows 注册表 `SteamPath` 与 `libraryfolders.vdf`）
fn collect_local_steamapps_dirs(extra_roots: Option<&[PathBuf]>) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Some(extra) = extra_roots {
        for r in extra {
            roots.push(r.clone());
        }
    } else {
        #[cfg(windows)]
        {
            use winreg::enums::HKEY_CURRENT_USER;
            use winreg::RegKey;
            if let Ok(hkcu) = RegKey::predef(HKEY_CURRENT_USER).open_subkey("Software\\Valve\\Steam")
            {
                if let Ok(steam_path) = hkcu.get_value::<String, _>("SteamPath") {
                    let trimmed = steam_path.trim();
                    if !trimmed.is_empty() {
                        roots.push(PathBuf::from(trimmed.replace('/', "\\")));
                    }
                }
            }
        }
        for fallback in [
            r"C:\Program Files (x86)\Steam",
            r"C:\Program Files\Steam",
            r"D:\Steam",
            r"E:\Steam",
        ] {
            roots.push(PathBuf::from(fallback));
        }
    }

    let mut steamapps_dirs: Vec<PathBuf> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut push_steamapps = |p: PathBuf| {
        if !p.is_dir() {
            return;
        }
        let key = p.to_string_lossy().to_ascii_lowercase();
        if seen.insert(key) {
            steamapps_dirs.push(p);
        }
    };

    for root in roots {
        let sa = if root
            .file_name()
            .and_then(|n| n.to_str())
            .map(|n| n.eq_ignore_ascii_case("steamapps"))
            .unwrap_or(false)
        {
            root.clone()
        } else {
            root.join("steamapps")
        };
        if !sa.is_dir() {
            continue;
        }
        push_steamapps(sa.clone());

        let vdf = sa.join("libraryfolders.vdf");
        if let Ok(text) = fs::read_to_string(&vdf) {
            for lib_path in extract_vdf_library_paths(&text) {
                push_steamapps(PathBuf::from(lib_path).join("steamapps"));
            }
        }
    }

    steamapps_dirs
}

fn extract_vdf_library_paths(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.lines() {
        let parts: Vec<&str> = line.split('"').collect();
        if parts.len() >= 4 && parts[1].eq_ignore_ascii_case("path") {
            let unescaped = parts[3].replace("\\\\", "\\");
            if !unescaped.trim().is_empty() {
                out.push(unescaped);
            }
        }
    }
    out
}

fn parse_vdf_kv_simple(text: &str, key: &str) -> Option<String> {
    for line in text.lines() {
        let parts: Vec<&str> = line.split('"').collect();
        if parts.len() >= 4 && parts[1].eq_ignore_ascii_case(key) {
            let val = parts[3].trim();
            if !val.is_empty() {
                return Some(val.to_string());
            }
        }
    }
    None
}

fn find_local_steam_game_by_app_id(
    steamapps_dirs: &[PathBuf],
    app_id: &str,
) -> Option<(PathBuf, PathBuf)> {
    let trimmed = app_id.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let acf_name = format!("appmanifest_{trimmed}.acf");
    for sa in steamapps_dirs {
        let acf_path = sa.join(&acf_name);
        if !acf_path.is_file() {
            continue;
        }
        let Ok(content) = fs::read_to_string(&acf_path) else {
            continue;
        };
        let Some(install_dir) = parse_vdf_kv_simple(&content, "installdir") else {
            continue;
        };
        let full_dir = sa.join("common").join(install_dir);
        if !full_dir.is_dir() {
            continue;
        }
        if let Ok(Some(discovered)) =
            inspect_single_game_dir(&full_dir, None, Some(trimmed.to_string()))
        {
            return Some((discovered.install_root, discovered.executable_rel));
        }
    }
    None
}

/// 将云端全部游戏清单（纯净本体索引 + 跨机规则目录）水合到本机「游戏库」：
/// - 绝不覆盖本机已存在游戏的目录或未提交存档（仅补齐缺失规则）；
/// - 有云端本体的单机游戏以 `managed_body` 归档占位进入「未安装」，详情页原地即可一键安装；
/// - Steam 游戏若新机本机 Steam 已装则自动匹配原地就绪，未装则以空路径进入「未安装」；
/// - 自动批量异步拉取缺失封面，并刷新本地商店磁盘缓存。
pub async fn hydrate_cloud_library_inner(
    app: Option<&AppHandle>,
    state: &DesktopAppState,
    remote_id: &str,
    force_refresh_bodies: bool,
    extra_steam_roots: Option<&[PathBuf]>,
) -> Result<CloudHydrateReport, AppErrorPayload> {
    let (storage, codec) = state.get_or_open_plain_remote(remote_id)?;
    let body_svc = BodyArchiveService::new(
        storage.clone(),
        codec.clone(),
        Arc::new(VaultBodyExclusionProvider::new(state.vault.clone())),
    );
    let coord = SyncCoordinator::new(
        remote_id.to_string(),
        state.vault.clone(),
        storage.clone(),
        codec,
        state.device_identity(),
    );

    let (groups_res, catalog_res) = tokio::join!(
        body_svc.list_all_remote_bodies_fast(force_refresh_bodies),
        coord.list_remote_catalog()
    );
    let body_groups: Vec<RemoteBodyGameGroup> = groups_res?;
    let remote_catalog: Vec<MergedRemoteCatalogGame> = catalog_res.unwrap_or_default();

    save_cached_store_groups(state, remote_id, &body_groups);

    let body_by_id: HashMap<String, &RemoteBodyGameGroup> = body_groups
        .iter()
        .map(|g| (g.game_id.clone(), g))
        .collect();
    let catalog_by_id: HashMap<String, &MergedRemoteCatalogGame> = remote_catalog
        .iter()
        .map(|c| (c.game_id.clone(), c))
        .collect();

    let mut all_ids: BTreeMap<String, ()> = BTreeMap::new();
    for id in body_by_id.keys() {
        all_ids.insert(id.clone(), ());
    }
    for id in catalog_by_id.keys() {
        all_ids.insert(id.clone(), ());
    }

    let managed_root: Option<PathBuf> = state
        .settings
        .lock()
        .unwrap()
        .managed_library_root
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);

    let mut steamapps_cache: Option<Vec<PathBuf>> = None;
    let mut newly_registered = 0usize;
    let mut steam_auto_matched = 0usize;
    let mut rules_imported = 0usize;

    for game_id in all_ids.keys() {
        let body = body_by_id.get(game_id).copied();
        let cat = catalog_by_id.get(game_id).copied();
        let existing = state.vault.get_game(game_id).ok();

        if let Some(existing_game) = existing {
            // 若本机此前是尚未绑定的 Steam 占位项，且如今本机 Steam 已装好，自动就地关联
            if existing_game.install_root.as_os_str().is_empty()
                && existing_game.platform_source == "steam"
            {
                if let Some(app_id) = existing_game.platform_app_id.as_deref() {
                    let dirs = steamapps_cache
                        .get_or_insert_with(|| collect_local_steamapps_dirs(extra_steam_roots));
                    if let Some((found_root, found_exe)) =
                        find_local_steam_game_by_app_id(dirs, app_id)
                    {
                        if state
                            .vault
                            .update_game_managed_install(
                                game_id,
                                &found_root,
                                Some(found_exe.as_path()),
                                "steam",
                            )
                            .is_ok()
                        {
                            steam_auto_matched += 1;
                        }
                    }
                }
            }
        } else {
            let display_name = cat
                .map(|c| c.display_name.clone())
                .or_else(|| body.map(|b| b.display_name.clone()))
                .unwrap_or_else(|| game_id.clone());
            let mut executable_rel = body
                .map(|b| PathBuf::from(&b.executable_rel))
                .or_else(|| cat.map(|c| PathBuf::from(&c.executable_rel)))
                .unwrap_or_default();

            let (platform_source, platform_app_id, install_root) = if body.is_some() {
                let placeholder_root = managed_root
                    .as_deref()
                    .map(|root| root.join(safe_managed_folder_name(game_id)))
                    .unwrap_or_default();
                (PlatformSource::ManagedBody, None, placeholder_root)
            } else if let Some(c) = cat {
                let src = parse_platform_source(&c.platform_source);
                let mut root = PathBuf::new();
                if src == PlatformSource::Steam {
                    if let Some(app_id) = c.platform_app_id.as_deref() {
                        let dirs = steamapps_cache.get_or_insert_with(|| {
                            collect_local_steamapps_dirs(extra_steam_roots)
                        });
                        if let Some((found_root, found_exe)) =
                            find_local_steam_game_by_app_id(dirs, app_id)
                        {
                            root = found_root;
                            executable_rel = found_exe;
                            steam_auto_matched += 1;
                        }
                    }
                }
                (src, c.platform_app_id.clone(), root)
            } else {
                (PlatformSource::Local, None, PathBuf::new())
            };

            state.vault.register_game(RegisterGameRequest {
                game_id: game_id.clone(),
                display_name,
                install_root,
                executable_rel,
                platform_source,
                platform_app_id,
            })?;
            newly_registered += 1;
        }

        if state.vault.get_active_rule(game_id).is_err() {
            if let Some(yaml) = cat.and_then(|c| c.rule_yaml.as_deref()) {
                if let Ok(mut doc) = serde_yaml::from_str::<SaveRuleDocument>(yaml) {
                    doc.game_id = game_id.clone();
                    if state.vault.set_active_rule(game_id, doc).is_ok() {
                        rules_imported += 1;
                    }
                }
            }
        }
    }

    let missing_cover_ids: Vec<String> = all_ids
        .keys()
        .filter(|gid| find_custom_cover_path(state, gid).is_none())
        .cloned()
        .collect();
    let covers_queued = missing_cover_ids.len();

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

    if newly_registered > 0 || steam_auto_matched > 0 || rules_imported > 0 {
        state.sync_daemon_watchlist();
        if let Some(a) = app {
            emit_event(
                a,
                EVENT_VAULT_WORKSPACE_CHANGED,
                serde_json::json!({
                    "gameId": "",
                    "headSnapshotId": "",
                    "activeBranch": "main",
                }),
            );
        }
    }

    let body_games_count = body_groups.len();
    let total_cloud_body_bytes: u64 = body_groups
        .iter()
        .flat_map(|g| g.versions.iter())
        .map(|v| v.archive_bytes)
        .sum();
    let store_cards = enrich_store_cards(state, body_groups);

    Ok(CloudHydrateReport {
        remote_id: remote_id.to_string(),
        total_cloud_games: all_ids.len(),
        newly_registered,
        steam_auto_matched,
        rules_imported,
        covers_queued,
        body_games_count,
        total_cloud_body_bytes,
        store_cards,
    })
}

#[tauri::command]
pub async fn sync_hydrate_cloud_library(
    app: AppHandle,
    state: State<'_, DesktopAppState>,
    remote_id: String,
    force_refresh_bodies: Option<bool>,
) -> Result<CloudHydrateReport, AppErrorPayload> {
    hydrate_cloud_library_inner(
        Some(&app),
        &state,
        &remote_id,
        force_refresh_bodies.unwrap_or(false),
        None,
    )
    .await
}

/// 供 `is_local_body_present` 与前端共享语义：仅当 `install_root` 非空路径且可访问时视为已安装
#[allow(dead_code)]
pub(crate) fn is_bound_path(path: &Path) -> bool {
    !path.as_os_str().is_empty()
}
