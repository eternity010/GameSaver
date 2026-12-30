use crate::commands::covers::{
    find_custom_cover_path, resolve_cover_bytes, write_cover_bytes_unchecked,
};
use crate::commands::library::is_local_body_present;
use crate::error::AppErrorPayload;
use crate::state::DesktopAppState;
use gamesaver_rule_engine::{normalize_for_compare, path_starts_with_ci};
use gamesaver_save_vault::{CommitSnapshotRequest, GameRecord, SnapshotKind};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use tauri::State;
use walkdir::WalkDir;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UninstallManagedBodyReport {
    pub game_id: String,
    pub removed_dir: String,
    pub reclaimed_bytes: u64,
    pub safety_snapshot_id: Option<String>,
}

pub(crate) fn safe_managed_folder_name(game_id: &str) -> String {
    let cleaned: String = game_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() {
        "managed-game".to_string()
    } else {
        cleaned
    }
}

pub(crate) fn require_managed_library_root(
    state: &DesktopAppState,
) -> Result<PathBuf, AppErrorPayload> {
    let root = state
        .settings
        .lock()
        .unwrap()
        .managed_library_root
        .clone()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            AppErrorPayload::validation(
                "尚未配置「统一单机游戏库根目录」，请先在「设置」中指定托管目录",
            )
        })?;
    let p = PathBuf::from(&root);
    if !p.is_absolute() {
        return Err(AppErrorPayload::validation(
            "统一单机游戏库根目录必须是绝对路径（例如 E:\\GameSaverLibrary）",
        ));
    }
    fs::create_dir_all(&p)
        .map_err(|e| AppErrorPayload::validation(format!("创建统一托管库目录失败：{e}")))?;
    Ok(p)
}

/// 将单机游戏目录安全**复制**到统一托管库 `<managed_library_root>/<game_id>/`（保留原目录作为备份）：
/// - 先复制到同级暂存目录 `.importing-<uuid>`，全部文件校验写入完成后再原子切换，避免半残目录；
/// - 严禁源目录与目标目录互相嵌套。
pub fn copy_game_dir_into_managed_library(
    state: &DesktopAppState,
    game_id: &str,
    src_dir: &Path,
) -> Result<PathBuf, AppErrorPayload> {
    if !src_dir.is_dir() {
        return Err(AppErrorPayload::validation(format!(
            "源游戏目录不存在：{}",
            src_dir.display()
        )));
    }
    let lib_root = require_managed_library_root(state)?;
    let dest_dir = lib_root.join(safe_managed_folder_name(game_id));

    if path_starts_with_ci(&dest_dir, src_dir) || path_starts_with_ci(src_dir, &dest_dir) {
        if src_dir.eq_ignore_ascii_case(&dest_dir) {
            return Ok(dest_dir);
        }
        return Err(AppErrorPayload::validation(
            "目标托管目录不能与源游戏目录互相包含，请更换统一托管库路径",
        ));
    }

    let staging_dir = lib_root.join(format!(
        ".importing-{}-{}",
        safe_managed_folder_name(game_id),
        &uuid::Uuid::new_v4().to_string()[..8]
    ));
    fs::create_dir_all(&staging_dir)
        .map_err(|e| AppErrorPayload::internal(format!("创建导入暂存目录失败：{e}")))?;

    let copy_res: Result<(), std::io::Error> = (|| {
        for entry in WalkDir::new(src_dir).follow_links(false) {
            let entry = entry.map_err(std::io::Error::other)?;
            let rel = entry
                .path()
                .strip_prefix(src_dir)
                .map_err(std::io::Error::other)?;
            if rel.as_os_str().is_empty() {
                continue;
            }
            let target = staging_dir.join(rel);
            if entry.file_type().is_dir() {
                fs::create_dir_all(&target)?;
            } else if entry.file_type().is_file() {
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent)?;
                }
                fs::copy(entry.path(), &target)?;
            }
        }
        Ok(())
    })();

    if let Err(e) = copy_res {
        let _ = fs::remove_dir_all(&staging_dir);
        return Err(AppErrorPayload::internal(format!(
            "复制游戏本体到统一托管库失败：{e}"
        )));
    }

    if dest_dir.exists() {
        let backup_old = lib_root.join(format!(
            ".replacing-{}-{}",
            safe_managed_folder_name(game_id),
            &uuid::Uuid::new_v4().to_string()[..8]
        ));
        if let Err(e) = fs::rename(&dest_dir, &backup_old) {
            let _ = fs::remove_dir_all(&staging_dir);
            return Err(AppErrorPayload::internal(format!(
                "无法替换已有托管目录（可能有文件被占用）：{e}"
            )));
        }
        if let Err(e) = fs::rename(&staging_dir, &dest_dir) {
            let _ = fs::rename(&backup_old, &dest_dir);
            let _ = fs::remove_dir_all(&staging_dir);
            return Err(AppErrorPayload::internal(format!(
                "切换新托管目录失败：{e}"
            )));
        }
        let _ = fs::remove_dir_all(&backup_old);
    } else if let Err(e) = fs::rename(&staging_dir, &dest_dir) {
        let _ = fs::remove_dir_all(&staging_dir);
        return Err(AppErrorPayload::internal(format!(
            "提交托管目录失败：{e}"
        )));
    }

    Ok(dest_dir)
}

pub fn migrate_game_to_managed_inner(
    state: &DesktopAppState,
    game_id: &str,
) -> Result<GameRecord, AppErrorPayload> {
    let _game_lock = state.try_lock_game_op(game_id, "迁移游戏本体")?;
    let game = state.vault.get_game(game_id)?;
    if matches!(
        game.platform_source.as_str(),
        "steam" | "epic" | "gog"
    ) {
        return Err(AppErrorPayload::validation(
            "Steam / Epic / GOG 官方平台游戏应保持原地零拷贝托管，不建议复制搬运本体",
        ));
    }

    let managed_dir = copy_game_dir_into_managed_library(state, game_id, &game.install_root)?;

    // 迁移到统一托管库前，将活跃规则中任何指向原游戏目录的绝对路径或裸相对路径自动归一化为 `<gameRoot>/...`
    if let Ok(mut active_rule) = state.vault.get_active_rule(game_id) {
        let mut changed = false;
        for scope in &mut active_rule.scopes {
            if let gamesaver_rule_engine::ScopeRule::File(f) = scope {
                if !f.root.trim().starts_with('<') {
                    if let Ok(resolved) = state.resolver.resolve_file_template(
                        &f.root,
                        &game.install_root,
                        game.steam_id_override.as_deref(),
                    ) {
                        let cand = state
                            .resolver
                            .canonicalize_to_template(&resolved.canonical_root, &game.install_root);
                        if cand.template != f.root {
                            f.root = cand.template;
                            changed = true;
                        }
                    }
                }
            }
        }
        if changed {
            let _ = state.vault.set_active_rule(game_id, active_rule);
        }
    }

    let updated = state
        .vault
        .update_game_managed_location(game_id, &managed_dir, "managed_body")?;
    state.sync_daemon_watchlist();
    Ok(updated)
}

pub fn uninstall_managed_body_inner(
    state: &DesktopAppState,
    game_id: &str,
) -> Result<UninstallManagedBodyReport, AppErrorPayload> {
    let _game_lock = state.try_lock_game_op(game_id, "卸载本地本体")?;
    let game = state.vault.get_game(game_id)?;
    let lib_root = require_managed_library_root(state)?;

    // 绝对安全红线：仅允许删除严格位于统一托管库根目录内的子目录，绝不误删 Steam 或外部原始目录
    let strictly_inside = path_starts_with_ci(&game.install_root, &lib_root)
        && normalize_for_compare(&game.install_root) != normalize_for_compare(&lib_root);
    if !strictly_inside {
        return Err(AppErrorPayload::validation(
            "安全拦截：该游戏不在统一单机托管库目录内，仅允许卸载统一托管库中的副本",
        ));
    }

    // 卸载前仅当本地本体确实存在时才自动保护未提交存档，杜绝重复卸载对空目录误提交 0 文件快照
    let mut safety_snapshot_id = None;
    if is_local_body_present(&game) && state.vault.get_active_rule(game_id).is_ok() {
        let diff = state.vault.inspect_workspace_diff(game_id)?;
        if diff.has_changes {
            let device_id = state.device_identity().device_id;
            if let Some(snap) = state.vault.commit_snapshot(CommitSnapshotRequest {
                game_id: game_id.to_string(),
                kind: SnapshotKind::PreRestore,
                device_id,
                note: Some("卸载本地托管本体前自动存档保护".to_string()),
                skip_if_unchanged: true,
                pinned: false,
            })? {
                safety_snapshot_id = Some(snap.snapshot_id);
            }
        }
    }

    // 卸载前若尚无持久化封面，将游戏目录自动识别到的封面（含 RPGM 加密标题图）缓存到本地 covers/，
    // 确保卸载重启后在库内仍保留封面图
    if game.install_root.is_dir() && find_custom_cover_path(state, game_id).is_none() {
        if let Some((_, bytes, "game_dir")) = resolve_cover_bytes(state, &game) {
            let _ = write_cover_bytes_unchecked(state, game_id, &bytes);
        }
    }

    let mut reclaimed_bytes = 0u64;
    if game.install_root.is_dir() {
        for entry in WalkDir::new(&game.install_root)
            .follow_links(false)
            .into_iter()
            .flatten()
        {
            if entry.file_type().is_file() {
                reclaimed_bytes = reclaimed_bytes
                    .saturating_add(entry.metadata().map(|m| m.len()).unwrap_or(0));
            }
            // Windows 上游戏目录常含只读文件，卸载前先统一剥离只读位防止 remove_dir_all 报权限拒绝
            if let Ok(meta) = entry.metadata() {
                let mut perms = meta.permissions();
                if perms.readonly() {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        perms.set_mode(perms.mode() | 0o200);
                    }
                    #[cfg(not(unix))]
                    {
                        #[allow(clippy::permissions_set_readonly_false)]
                        perms.set_readonly(false);
                    }
                    let _ = fs::set_permissions(entry.path(), perms);
                }
            }
        }
        fs::remove_dir_all(&game.install_root)
            .map_err(|e| AppErrorPayload::internal(format!("移除本地托管本体目录失败：{e}")))?;
    }
    let _ = state.vault.set_installed_body_meta(game_id, None);

    Ok(UninstallManagedBodyReport {
        game_id: game_id.to_string(),
        removed_dir: game.install_root.to_string_lossy().into_owned(),
        reclaimed_bytes,
        safety_snapshot_id,
    })
}

#[tauri::command]
pub fn library_migrate_to_managed(
    state: State<'_, DesktopAppState>,
    game_id: String,
) -> Result<GameRecord, AppErrorPayload> {
    migrate_game_to_managed_inner(&state, &game_id)
}

#[tauri::command]
pub fn library_uninstall_managed_body(
    state: State<'_, DesktopAppState>,
    game_id: String,
) -> Result<UninstallManagedBodyReport, AppErrorPayload> {
    uninstall_managed_body_inner(&state, &game_id)
}

pub fn resolve_existing_install_dir_inner(
    state: &DesktopAppState,
    game_id: &str,
) -> Result<PathBuf, AppErrorPayload> {
    let game = state.vault.get_game(game_id)?;
    if game.install_root.as_os_str().is_empty() || !game.install_root.is_dir() {
        return Err(AppErrorPayload::validation(
            "本地游戏目录不存在（可能已卸载云端归档或路径已移动）",
        ));
    }
    Ok(game.install_root)
}

#[tauri::command]
pub fn library_open_install_dir(
    state: State<'_, DesktopAppState>,
    game_id: String,
) -> Result<String, AppErrorPayload> {
    let dir = resolve_existing_install_dir_inner(&state, &game_id)?;
    #[cfg(target_os = "windows")]
    let spawn_res = std::process::Command::new("explorer").arg(&dir).spawn();
    #[cfg(target_os = "macos")]
    let spawn_res = std::process::Command::new("open").arg(&dir).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let spawn_res = std::process::Command::new("xdg-open").arg(&dir).spawn();

    spawn_res.map_err(|e| AppErrorPayload::internal(format!("打开游戏目录失败：{e}")))?;
    Ok(dir.to_string_lossy().into_owned())
}

trait PathEqCi {
    fn eq_ignore_ascii_case(&self, other: &Path) -> bool;
}

impl PathEqCi for Path {
    fn eq_ignore_ascii_case(&self, other: &Path) -> bool {
        gamesaver_rule_engine::normalize_for_compare(self)
            == gamesaver_rule_engine::normalize_for_compare(other)
    }
}
