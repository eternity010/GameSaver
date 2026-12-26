use crate::commands::dto::{GameListItem, RegisterGameInput, ScannedGamePreview};
use crate::commands::managed_library::copy_game_dir_into_managed_library;
use crate::error::AppErrorPayload;
use crate::state::DesktopAppState;
use gamesaver_rule_engine::{
    derive_game_identity, discover_games_in_dir, inspect_single_game_dir, normalize_for_compare,
    GameIdentityFingerprint, GameProbeInput, IdentityProbeInput, PeMetadata, PlatformSource,
};
use gamesaver_save_vault::{GameRecord, RegisterGameRequest};
use std::path::{Path, PathBuf};
use tauri::State;

fn resolve_game_identity(
    state: &DesktopAppState,
    install_root: &Path,
    executable_rel: &Path,
    display_name: &str,
    platform_source: PlatformSource,
    platform_app_id: Option<&str>,
    pe_metadata: Option<&PeMetadata>,
) -> GameIdentityFingerprint {
    let mut fp = derive_game_identity(&IdentityProbeInput {
        install_root,
        executable_rel,
        display_name,
        platform_source,
        platform_app_id,
        pe_metadata,
    });

    // 若本机已注册过同目录或同平台 AppID 的游戏，沿用已有 game_id 保持平滑兼容
    if let Ok(existing) = state.vault.list_games() {
        let root_norm = normalize_for_compare(install_root);
        let plat_str = serde_json::to_value(platform_source)
            .ok()
            .and_then(|v| v.as_str().map(ToString::to_string))
            .unwrap_or_else(|| "local".to_string());
        if let Some(found) = existing.into_iter().find(|g| {
            normalize_for_compare(&g.install_root) == root_norm
                || (platform_app_id.is_some()
                    && g.platform_source == plat_str
                    && g.platform_app_id.as_deref() == platform_app_id)
        }) {
            fp.game_id = found.game_id;
        }
    }
    fp
}

pub(crate) fn is_local_body_present(game: &GameRecord) -> bool {
    if !game.install_root.is_dir() {
        return false;
    }
    if game.executable_rel.as_os_str().is_empty() {
        return true;
    }
    game.install_root.join(&game.executable_rel).is_file()
}

#[tauri::command]
pub fn library_list_games(
    state: State<'_, DesktopAppState>,
) -> Result<Vec<GameListItem>, AppErrorPayload> {
    let games = state.vault.list_games()?;
    let latest_snaps = state
        .vault
        .latest_snapshot_timestamps()
        .unwrap_or_default();
    let mut out = Vec::with_capacity(games.len());
    for g in games {
        let local_body_present = is_local_body_present(&g);
        let has_active_rule = state.vault.get_active_rule(&g.game_id).is_ok();
        let pending_suggestion_count = state
            .vault
            .list_rule_suggestions(Some(&g.game_id), true)
            .map(|v| v.len())
            .unwrap_or(0);
        let has_conflict_branch = state
            .vault
            .list_branches(&g.game_id)
            .map(|bs| bs.iter().any(|b| b.is_conflict))
            .unwrap_or(false);
        let last_activity_at = latest_snaps
            .get(&g.game_id)
            .copied()
            .unwrap_or(g.created_at);
        out.push(GameListItem {
            game_id: g.game_id,
            display_name: g.display_name,
            install_root: g.install_root.to_string_lossy().into_owned(),
            executable_rel: g.executable_rel.to_string_lossy().replace('\\', "/"),
            platform_source: g.platform_source,
            platform_app_id: g.platform_app_id,
            active_branch: g.active_branch,
            head_snapshot_id: g.head_snapshot_id,
            has_active_rule,
            local_body_present,
            pending_suggestion_count,
            has_conflict_branch,
            created_at: g.created_at,
            last_activity_at,
            updated_at: g.updated_at,
        });
    }
    Ok(out)
}

#[tauri::command]
pub fn library_scan_directory(
    state: State<'_, DesktopAppState>,
    dir: String,
) -> Result<Vec<ScannedGamePreview>, AppErrorPayload> {
    let discovered = discover_games_in_dir(&PathBuf::from(dir.trim()))?;
    let mut previews = Vec::with_capacity(discovered.len());
    for g in discovered {
        let identity = resolve_game_identity(
            &state,
            &g.install_root,
            &g.executable_rel,
            &g.display_name,
            g.platform_source,
            g.platform_app_id.as_deref(),
            g.pe_metadata.as_ref(),
        );
        let recognition = state.engine.probe(&GameProbeInput {
            game_id: identity.game_id.clone(),
            install_root: g.install_root.clone(),
            executable_rel: g.executable_rel.clone(),
            display_name: Some(g.display_name.clone()),
            platform_source: g.platform_source,
            platform_app_id: g.platform_app_id.clone(),
        })?;
        previews.push(ScannedGamePreview {
            suggested_game_id: identity.game_id,
            display_name: g.display_name,
            install_root: g.install_root.to_string_lossy().into_owned(),
            executable_rel: g.executable_rel.to_string_lossy().replace('\\', "/"),
            platform_source: g.platform_source,
            platform_app_id: g.platform_app_id,
            identity_basis: identity.basis,
            identity_detail: identity.basis_detail,
            recognition,
        });
    }
    Ok(previews)
}

fn infer_steam_metadata_for_game_dir(install_root: &std::path::Path) -> Option<(String, String)> {
    let dir_name = install_root.file_name()?.to_str()?;
    let common_dir = install_root.parent()?;
    if !common_dir
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("common"))
    {
        return None;
    }
    let steamapps_dir = common_dir.parent()?;
    if !steamapps_dir
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("steamapps"))
    {
        return None;
    }
    let entries = std::fs::read_dir(steamapps_dir).ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        let fname = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if !(fname.starts_with("appmanifest_") && fname.ends_with(".acf")) {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(&p) else {
            continue;
        };
        let mut appid = None;
        let mut name = None;
        let mut installdir = None;
        for line in content.lines() {
            let mut parts = line.split('"');
            let _ = parts.next();
            let key = parts.next();
            let _ = parts.next();
            let val = parts.next();
            if let (Some(k), Some(v)) = (key, val) {
                match k {
                    "appid" => appid = Some(v.to_string()),
                    "name" => name = Some(v.to_string()),
                    "installdir" => installdir = Some(v.to_string()),
                    _ => {}
                }
            }
        }
        if installdir
            .as_deref()
            .is_some_and(|d| d.eq_ignore_ascii_case(dir_name))
        {
            if let Some(id) = appid {
                return Some((id, name.unwrap_or_else(|| dir_name.to_string())));
            }
        }
    }
    None
}

pub(crate) fn infer_root_and_exe_rel(
    exe_path: &std::path::Path,
) -> Result<(PathBuf, PathBuf), AppErrorPayload> {
    let parent = exe_path
        .parent()
        .ok_or_else(|| AppErrorPayload::validation("无法解析可执行文件所在目录"))?;
    let file_name = exe_path
        .file_name()
        .ok_or_else(|| AppErrorPayload::validation("无效可执行文件名"))?;

    // 兼容 Unreal / 多层子目录结构：<GameRoot>/Binaries/Win64/Game-Win64-Shipping.exe
    let parent_name = parent.file_name().and_then(|n| n.to_str()).unwrap_or("");
    if (parent_name.eq_ignore_ascii_case("Win64") || parent_name.eq_ignore_ascii_case("Win32"))
        && parent
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case("Binaries"))
    {
        if let Some(game_root) = parent.parent().and_then(|p| p.parent()) {
            if let Ok(rel) = exe_path.strip_prefix(game_root) {
                return Ok((game_root.to_path_buf(), rel.to_path_buf()));
            }
        }
    }
    Ok((parent.to_path_buf(), PathBuf::from(file_name)))
}

pub fn probe_single_path(
    state: &DesktopAppState,
    path: &std::path::Path,
) -> Result<ScannedGamePreview, AppErrorPayload> {
    let (install_root, exe_rel, discovered) = if path.is_file() {
        let is_exe = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("exe"));
        if !is_exe {
            return Err(AppErrorPayload::validation(format!(
                "请拖入或选择游戏 .exe 启动文件或游戏目录（不支持 {}）",
                path.file_name().and_then(|n| n.to_str()).unwrap_or("该文件")
            )));
        }
        let (root, rel) = infer_root_and_exe_rel(path)?;
        let disc = inspect_single_game_dir(&root, None, None)?;
        (root, rel, disc)
    } else if path.is_dir() {
        let disc = inspect_single_game_dir(path, None, None)?
            .ok_or_else(|| AppErrorPayload::validation("目录中未找到游戏可执行文件"))?;
        (disc.install_root.clone(), disc.executable_rel.clone(), Some(disc))
    } else {
        return Err(AppErrorPayload::validation(format!(
            "路径不存在：{}",
            path.display()
        )));
    };

    let steam_meta = infer_steam_metadata_for_game_dir(&install_root);
    let display_name = steam_meta
        .as_ref()
        .map(|(_, name)| name.clone())
        .or_else(|| discovered.as_ref().map(|d| d.display_name.clone()))
        .or_else(|| {
            install_root
                .file_name()
                .and_then(|n| n.to_str())
                .map(ToString::to_string)
        })
        .unwrap_or_else(|| "Unknown Game".to_string());
    let platform_source = if steam_meta.is_some() {
        PlatformSource::Steam
    } else {
        discovered
            .as_ref()
            .map(|d| d.platform_source)
            .unwrap_or(PlatformSource::Local)
    };
    let platform_app_id = steam_meta
        .map(|(id, _)| id)
        .or_else(|| discovered.as_ref().and_then(|d| d.platform_app_id.clone()));
    let identity = resolve_game_identity(
        state,
        &install_root,
        &exe_rel,
        &display_name,
        platform_source,
        platform_app_id.as_deref(),
        discovered.as_ref().and_then(|d| d.pe_metadata.as_ref()),
    );

    let recognition = state.engine.probe(&GameProbeInput {
        game_id: identity.game_id.clone(),
        install_root: install_root.clone(),
        executable_rel: exe_rel.clone(),
        display_name: Some(display_name.clone()),
        platform_source,
        platform_app_id: platform_app_id.clone(),
    })?;

    Ok(ScannedGamePreview {
        suggested_game_id: identity.game_id,
        display_name,
        install_root: install_root.to_string_lossy().into_owned(),
        executable_rel: exe_rel.to_string_lossy().replace('\\', "/"),
        platform_source,
        platform_app_id,
        identity_basis: identity.basis,
        identity_detail: identity.basis_detail,
        recognition,
    })
}

#[tauri::command]
pub fn library_probe_single(
    state: State<'_, DesktopAppState>,
    target: String,
) -> Result<ScannedGamePreview, AppErrorPayload> {
    probe_single_path(&state, &PathBuf::from(target.trim()))
}

#[tauri::command]
pub fn library_probe_paths(
    state: State<'_, DesktopAppState>,
    paths: Vec<String>,
) -> Result<Vec<ScannedGamePreview>, AppErrorPayload> {
    probe_paths_inner(&state, &paths)
}

pub fn probe_paths_inner(
    state: &DesktopAppState,
    paths: &[String],
) -> Result<Vec<ScannedGamePreview>, AppErrorPayload> {
    use std::collections::HashSet;

    let mut previews = Vec::new();
    let mut seen = HashSet::<(String, String)>::new();
    let mut last_err: Option<AppErrorPayload> = None;

    for raw in paths {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let path = PathBuf::from(trimmed);
        if path.is_file() {
            match probe_single_path(state, &path) {
                Ok(p) => {
                    let key = (
                        p.install_root.to_ascii_lowercase(),
                        p.executable_rel.to_ascii_lowercase(),
                    );
                    if seen.insert(key) {
                        previews.push(p);
                    }
                }
                Err(e) => last_err = Some(e),
            }
        } else if path.is_dir() {
            // 先按单游戏目录探查；若非单游戏目录则按游戏库/合集目录批量扫描
            if let Ok(p) = probe_single_path(state, &path) {
                let key = (
                    p.install_root.to_ascii_lowercase(),
                    p.executable_rel.to_ascii_lowercase(),
                );
                if seen.insert(key) {
                    previews.push(p);
                }
                continue;
            }
            match discover_games_in_dir(&path) {
                Ok(discovered) => {
                    for g in discovered {
                        let identity = resolve_game_identity(
                            state,
                            &g.install_root,
                            &g.executable_rel,
                            &g.display_name,
                            g.platform_source,
                            g.platform_app_id.as_deref(),
                            g.pe_metadata.as_ref(),
                        );
                        let Ok(recognition) = state.engine.probe(&GameProbeInput {
                            game_id: identity.game_id.clone(),
                            install_root: g.install_root.clone(),
                            executable_rel: g.executable_rel.clone(),
                            display_name: Some(g.display_name.clone()),
                            platform_source: g.platform_source,
                            platform_app_id: g.platform_app_id.clone(),
                        }) else {
                            continue;
                        };
                        let preview = ScannedGamePreview {
                            suggested_game_id: identity.game_id,
                            display_name: g.display_name,
                            install_root: g.install_root.to_string_lossy().into_owned(),
                            executable_rel: g.executable_rel.to_string_lossy().replace('\\', "/"),
                            platform_source: g.platform_source,
                            platform_app_id: g.platform_app_id,
                            identity_basis: identity.basis,
                            identity_detail: identity.basis_detail,
                            recognition,
                        };
                        let key = (
                            preview.install_root.to_ascii_lowercase(),
                            preview.executable_rel.to_ascii_lowercase(),
                        );
                        if seen.insert(key) {
                            previews.push(preview);
                        }
                    }
                }
                Err(e) => last_err = Some(e.into()),
            }
        }
    }

    if previews.is_empty() {
        if let Some(err) = last_err {
            return Err(err);
        }
        return Err(AppErrorPayload::validation(
            "未在拖入的路径中识别到游戏启动程序（请拖入 .exe 或游戏目录）",
        ));
    }
    Ok(previews)
}

pub fn register_games_inner(
    state: &DesktopAppState,
    items: Vec<RegisterGameInput>,
) -> Result<Vec<GameRecord>, AppErrorPayload> {
    let mut records = Vec::with_capacity(items.len());
    for item in items {
        let game_id = item.game_id.trim().to_string();
        if game_id.is_empty()
            || !game_id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return Err(AppErrorPayload::validation(
                "game_id 不能为空且仅支持英文字母、数字、连字符(-)与下划线(_)",
            ));
        }
        let display_name = item.display_name.trim().to_string();
        if display_name.is_empty() {
            return Err(AppErrorPayload::validation("游戏名称不能为空"));
        }

        let mut install_root = PathBuf::from(&item.install_root);
        let mut platform_source = item.platform_source;

        // 对非官方单机游戏：若用户勾选「复制到统一托管库」，先完整复制到托管目录（保留原目录备份）
        if item.import_to_managed_library && platform_source == PlatformSource::Local {
            install_root =
                copy_game_dir_into_managed_library(state, &game_id, &install_root)?;
            platform_source = PlatformSource::ManagedBody;
        }

        let record = state.vault.register_game(RegisterGameRequest {
            game_id: game_id.clone(),
            display_name,
            install_root,
            executable_rel: PathBuf::from(item.executable_rel),
            platform_source,
            platform_app_id: item.platform_app_id,
        })?;
        if let Some(mut rule) = item.initial_rule {
            rule.game_id = game_id.clone();
            state.vault.set_active_rule(&game_id, rule)?;
        }
        records.push(record);
    }
    state.sync_daemon_watchlist();
    Ok(records)
}

#[tauri::command]
pub fn library_register_games(
    state: State<'_, DesktopAppState>,
    items: Vec<RegisterGameInput>,
) -> Result<Vec<GameRecord>, AppErrorPayload> {
    register_games_inner(&state, items)
}

pub fn rename_game_inner(
    state: &DesktopAppState,
    game_id: &str,
    display_name: &str,
) -> Result<GameRecord, AppErrorPayload> {
    let trimmed = display_name.trim();
    if trimmed.is_empty() {
        return Err(AppErrorPayload::validation("游戏显示名称不能为空"));
    }
    Ok(state.vault.rename_game(game_id, trimmed)?)
}

#[tauri::command]
pub fn library_rename_game(
    state: State<'_, DesktopAppState>,
    game_id: String,
    display_name: String,
) -> Result<GameRecord, AppErrorPayload> {
    rename_game_inner(&state, &game_id, &display_name)
}

#[tauri::command]
pub fn library_update_install_root(
    state: State<'_, DesktopAppState>,
    game_id: String,
    new_root: String,
) -> Result<(), AppErrorPayload> {
    state
        .vault
        .update_game_install_root(&game_id, &PathBuf::from(new_root.trim()))?;
    state.sync_daemon_watchlist();
    Ok(())
}
