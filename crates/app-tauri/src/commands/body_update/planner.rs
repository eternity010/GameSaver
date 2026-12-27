use super::{BodyUpdateMode, BodyUpdatePreview};
use crate::commands::library::is_local_body_present;
use crate::commands::managed_library::{require_managed_library_root, safe_managed_folder_name};
use crate::error::AppErrorPayload;
use crate::state::DesktopAppState;
use gamesaver_body_archive_ext::archive::build_ci_globset;
use gamesaver_body_archive_ext::check_disk_space;
use gamesaver_rule_engine::{
    derive_game_identity, discover_portable_relative_scopes, inspect_single_game_dir,
    merge_unique_scopes, normalize_for_compare, path_starts_with_ci, IdentityBasis,
    IdentityProbeInput, PlatformSource,
};
use gamesaver_save_vault::GameRecord;
use gamesaver_sync_engine::{BodyExclusionProvider, VaultBodyExclusionProvider};
use std::fs;
use std::path::{Component, Path, PathBuf};
use walkdir::WalkDir;

const FULL_REPLACE_HEADROOM_BYTES: u64 = 128 * 1024 * 1024;
const OVERLAY_PATCH_HEADROOM_BYTES: u64 = 64 * 1024 * 1024;

/// 常见游戏内部目录名：在探测单层套娃解压时绝不误拆这些补丁子目录
const INNER_GAME_DIR_NAMES: &[&str] = &[
    "www",
    "game",
    "data",
    "saved",
    "plugins",
    "mods",
    "patch",
    "locales",
    "audio",
    "img",
    "js",
    "movies",
    "fonts",
    "streamingassets",
    "managed",
    "resources",
    "bin",
    "content",
    "engine",
];

pub(super) struct PreparedSourcePlan {
    pub preview: BodyUpdatePreview,
    pub target_dir: PathBuf,
    pub final_executable_rel: PathBuf,
    pub files_to_copy: Vec<(PathBuf, String, u64)>,
}

fn ensure_safe_rel_path(raw: &str) -> Result<PathBuf, AppErrorPayload> {
    let trimmed = raw.trim().replace('\\', "/");
    if trimmed.is_empty() {
        return Err(AppErrorPayload::validation("启动程序相对路径不能为空"));
    }
    let rel = PathBuf::from(&trimmed);
    if rel.is_absolute()
        || rel.components().any(|c| {
            matches!(
                c,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        return Err(AppErrorPayload::validation(format!(
            "非法启动程序相对路径：{trimmed}"
        )));
    }
    Ok(rel)
}

fn resolve_target_dir(
    state: &DesktopAppState,
    game: &GameRecord,
) -> Result<PathBuf, AppErrorPayload> {
    if matches!(game.platform_source.as_str(), "steam" | "epic" | "gog") {
        return Err(AppErrorPayload::validation(
            "Steam / Epic / GOG 官方平台游戏请直接在官方客户端原地更新，GameSaver 零拷贝会自动跟进",
        ));
    }
    let lib_root = require_managed_library_root(state)?;
    if game.platform_source == "managed_body"
        && !game.install_root.as_os_str().is_empty()
        && path_starts_with_ci(&game.install_root, &lib_root)
        && normalize_for_compare(&game.install_root) != normalize_for_compare(&lib_root)
    {
        return Ok(game.install_root.clone());
    }
    Ok(lib_root.join(safe_managed_folder_name(&game.game_id)))
}

fn resolve_source_input(
    source_input: &Path,
    target_dir: &Path,
    local_body_present: bool,
) -> Result<(PathBuf, Option<String>, bool), AppErrorPayload> {
    if !source_input.exists() {
        return Err(AppErrorPayload::validation(format!(
            "源路径不存在：{}",
            source_input.display()
        )));
    }
    if source_input.is_file() {
        let is_exe = source_input
            .extension()
            .and_then(|s| s.to_str())
            .map(|e| e.eq_ignore_ascii_case("exe"))
            .unwrap_or(false);
        if !is_exe {
            return Err(AppErrorPayload::validation(
                "请选择新版游戏文件夹或新版 .exe 启动程序",
            ));
        }
        let parent = source_input
            .parent()
            .ok_or_else(|| AppErrorPayload::validation("无法解析所选 .exe 的上级目录"))?;
        let exe_name = source_input
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| AppErrorPayload::validation("无法解析启动程序文件名"))?;
        return Ok((parent.to_path_buf(), Some(exe_name.to_string()), false));
    }

    // 目录模式：自动穿透单层套娃解压（跳过常见游戏内部目录与已在目标中存在的子目录，避免误拆补丁包）
    let mut current = source_input.to_path_buf();
    let mut unwrapped = false;
    for _ in 0..2 {
        let Ok(rd) = fs::read_dir(&current) else {
            break;
        };
        let mut has_files = false;
        let mut child_dirs = Vec::new();
        for entry in rd.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_file() {
                has_files = true;
                break;
            } else if ft.is_dir() {
                child_dirs.push(entry.path());
            }
        }
        if has_files || child_dirs.len() != 1 {
            break;
        }
        let only = &child_dirs[0];
        let name_lower = only
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let is_inner_game_dir = INNER_GAME_DIR_NAMES.contains(&name_lower.as_str())
            || name_lower.ends_with("_data")
            || (local_body_present
                && only
                    .file_name()
                    .map(|n| target_dir.join(n).is_dir())
                    .unwrap_or(false));
        if is_inner_game_dir {
            break;
        }
        current = only.clone();
        unwrapped = true;
    }
    Ok((current, None, unwrapped))
}

fn check_blocking_runtime_state(state: &DesktopAppState, game_id: &str) -> Option<String> {
    if state
        .orchestrator
        .lock()
        .unwrap()
        .list_active_sessions()
        .iter()
        .any(|s| s.game_id == game_id)
    {
        return Some("游戏当前正在运行，请先退出游戏后再更新本体".to_string());
    }
    if state.body_transfers.has_active_for_game(game_id) {
        return Some("该游戏有正在进行的云端本体上传/下载任务，请等待完成或先取消".to_string());
    }
    None
}

fn measure_existing_body<F>(target_dir: &Path, is_excluded: F) -> (usize, u64)
where
    F: Fn(&str) -> bool,
{
    if !target_dir.is_dir() {
        return (0, 0);
    }
    let mut files = 0usize;
    let mut bytes = 0u64;
    for entry in WalkDir::new(target_dir).follow_links(false).into_iter().flatten() {
        if !entry.file_type().is_file() {
            continue;
        }
        let Ok(rel) = entry.path().strip_prefix(target_dir) else {
            continue;
        };
        let rel_slash = rel.to_string_lossy().replace('\\', "/");
        if is_excluded(&rel_slash.to_ascii_lowercase()) {
            continue;
        }
        files += 1;
        bytes = bytes.saturating_add(entry.metadata().map(|m| m.len()).unwrap_or(0));
    }
    (files, bytes)
}

fn format_mb(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    }
}

pub(super) fn build_update_plan(
    state: &DesktopAppState,
    game_id: &str,
    source_path: &str,
    mode_override: Option<BodyUpdateMode>,
    executable_rel_override: Option<&str>,
) -> Result<PreparedSourcePlan, AppErrorPayload> {
    let game = state.vault.get_game(game_id)?;
    let target_dir = resolve_target_dir(state, &game)?;
    let local_body_present = is_local_body_present(&game);
    let src_trimmed = source_path.trim();
    if src_trimmed.is_empty() {
        return Err(AppErrorPayload::validation(
            "请先选择新版游戏目录或 .exe 文件",
        ));
    }
    let (resolved_source_dir, explicit_exe, unwrapped_nested_dir) =
        resolve_source_input(Path::new(src_trimmed), &target_dir, local_body_present)?;

    if path_starts_with_ci(&target_dir, &resolved_source_dir)
        || path_starts_with_ci(&resolved_source_dir, &target_dir)
    {
        return Err(AppErrorPayload::validation(
            "源更新目录不能与当前托管目录相同或互相包含，请选择独立目录",
        ));
    }

    let current_exe_rel = game.executable_rel.to_string_lossy().replace('\\', "/");
    let discovered = inspect_single_game_dir(&resolved_source_dir, None, None)
        .ok()
        .flatten();
    let detected_executable_rel = if let Some(ref exe) = explicit_exe {
        Some(exe.replace('\\', "/"))
    } else if !current_exe_rel.is_empty()
        && resolved_source_dir.join(&game.executable_rel).is_file()
    {
        Some(current_exe_rel.clone())
    } else {
        discovered
            .as_ref()
            .map(|d| d.executable_rel.to_string_lossy().replace('\\', "/"))
    };

    // 先扫描源目录（跳过受保护存档）并测量旧版基线，以便准确识别「含主 .exe 的小体积增量补丁」
    let exclusions = VaultBodyExclusionProvider::new(state.vault.clone())
        .protected_relative_exclusions(game_id)
        .unwrap_or_default();
    let exclude_set = build_ci_globset(&exclusions);

    let mut files_to_copy = Vec::new();
    let mut source_total_bytes = 0u64;
    let mut skipped_save_files = 0usize;
    let mut raw_overwrite_count = 0usize;
    let mut raw_added_count = 0usize;

    for entry in WalkDir::new(&resolved_source_dir)
        .follow_links(false)
        .into_iter()
        .flatten()
    {
        if !entry.file_type().is_file() {
            continue;
        }
        let Ok(rel) = entry.path().strip_prefix(&resolved_source_dir) else {
            continue;
        };
        let rel_slash = rel.to_string_lossy().replace('\\', "/");
        if exclude_set
            .as_ref()
            .map(|g| g.is_match(rel_slash.to_ascii_lowercase()))
            .unwrap_or(false)
        {
            skipped_save_files += 1;
            continue;
        }
        let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
        source_total_bytes = source_total_bytes.saturating_add(size);
        if local_body_present {
            if target_dir.join(rel).is_file() {
                raw_overwrite_count += 1;
            } else {
                raw_added_count += 1;
            }
        }
        files_to_copy.push((entry.path().to_path_buf(), rel_slash, size));
    }

    let (existing_body_files, existing_body_bytes) = if local_body_present {
        measure_existing_body(&target_dir, |rel_lower| {
            exclude_set
                .as_ref()
                .map(|g| g.is_match(rel_lower))
                .unwrap_or(false)
        })
    } else {
        (0, 0)
    };
    let suspected_partial_patch_with_exe = local_body_present
        && detected_executable_rel.is_some()
        && !files_to_copy.is_empty()
        && ((existing_body_files >= 5
            && files_to_copy.len().saturating_mul(3) <= existing_body_files)
            || (existing_body_bytes >= 4 * 1024 * 1024
                && source_total_bytes.saturating_mul(4) <= existing_body_bytes));

    let recommended_mode = if !local_body_present {
        BodyUpdateMode::FullReplace
    } else if detected_executable_rel.is_none() || suspected_partial_patch_with_exe {
        BodyUpdateMode::OverlayPatch
    } else {
        BodyUpdateMode::FullReplace
    };
    let selected_mode = mode_override.unwrap_or(recommended_mode);
    let (overwrite_file_count, added_file_count) = if selected_mode == BodyUpdateMode::OverlayPatch {
        (raw_overwrite_count, raw_added_count)
    } else {
        (0, 0)
    };

    let effective_exe_rel = if let Some(ov) = executable_rel_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        ensure_safe_rel_path(ov)?
            .to_string_lossy()
            .replace('\\', "/")
    } else if selected_mode == BodyUpdateMode::OverlayPatch {
        // 补丁模式默认严守原启动程序不变，避免补丁包里附带的辅助 .exe 覆盖原有主启动器
        current_exe_rel.clone()
    } else {
        detected_executable_rel.clone().unwrap_or_default()
    };

    let executable_changed = !effective_exe_rel.is_empty()
        && !effective_exe_rel.eq_ignore_ascii_case(&current_exe_rel);

    // 跨游戏 / 疑似带主程序的小体积补丁防误覆写检测（仅在完整替换模式下触发强确认）
    let mut identity_warning = None;
    if selected_mode == BodyUpdateMode::FullReplace && !effective_exe_rel.is_empty() {
        let old_stem = Path::new(&current_exe_rel)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let new_stem = Path::new(&effective_exe_rel)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let fallback_name = resolved_source_dir
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(&game.display_name);
        let probe_name = discovered
            .as_ref()
            .map(|d| d.display_name.as_str())
            .unwrap_or(fallback_name);
        let ident = derive_game_identity(&IdentityProbeInput {
            install_root: &resolved_source_dir,
            executable_rel: Path::new(&effective_exe_rel),
            display_name: probe_name,
            platform_source: PlatformSource::Local,
            platform_app_id: None,
            pe_metadata: discovered.as_ref().and_then(|d| d.pe_metadata.as_ref()),
        });
        let strong_engine_id = !matches!(ident.basis, IdentityBasis::NormalizedTitle);
        if suspected_partial_patch_with_exe {
            identity_warning = Some(format!(
                "源目录仅含 {} 个文件（{}），远少于当前已安装本体（{} 个文件 / {}），疑似「带主程序的增量补丁包」；选择完整替换会清空旧版其余资源，建议改用「增量补丁覆盖」",
                files_to_copy.len(),
                format_mb(source_total_bytes),
                existing_body_files,
                format_mb(existing_body_bytes),
            ));
        } else if strong_engine_id && ident.game_id != game.game_id && old_stem != new_stem {
            identity_warning = Some(format!(
                "源目录识别到的游戏标识为「{}」（启动程序 {}），与当前游戏（{}）不一致，请仔细核对避免选错游戏",
                ident.basis_detail, effective_exe_rel, current_exe_rel
            ));
        } else if executable_changed {
            identity_warning = Some(format!(
                "新版启动程序路径与旧版不同：{} → {}，请确认这是同一款游戏的新版本",
                current_exe_rel, effective_exe_rel
            ));
        }
    }

    let patch_alignment_warning = if selected_mode == BodyUpdateMode::OverlayPatch
        && overwrite_file_count == 0
        && added_file_count > 0
    {
        Some(format!(
            "补丁目录中的 {} 个文件与当前游戏目录均无同名重合（覆盖 0 个旧文件），请检查解压层级是否对齐或是否选错了目标游戏。",
            added_file_count
        ))
    } else {
        None
    };

    let mut new_portable_save_scopes = Vec::new();
    if selected_mode == BodyUpdateMode::FullReplace {
        let portable = discover_portable_relative_scopes(&resolved_source_dir);
        if !portable.scopes.is_empty() {
            if let Ok(mut existing_rule) = state.vault.get_active_rule(game_id) {
                new_portable_save_scopes = merge_unique_scopes(&mut existing_rule, portable.scopes);
            }
        }
    }

    let required_disk_bytes = match selected_mode {
        BodyUpdateMode::FullReplace => {
            source_total_bytes.saturating_add(FULL_REPLACE_HEADROOM_BYTES)
        }
        BodyUpdateMode::OverlayPatch => source_total_bytes
            .saturating_mul(2)
            .saturating_add(OVERLAY_PATCH_HEADROOM_BYTES),
    };
    let (disk_space_ok, disk_space_error) =
        match check_disk_space(&target_dir, required_disk_bytes) {
            Ok(()) => (true, None),
            Err(err) => (false, Some(err.to_string())),
        };

    let mut blocking_reason = check_blocking_runtime_state(state, game_id);
    if blocking_reason.is_none() && files_to_copy.is_empty() {
        blocking_reason =
            Some("源目录中未找到可更新的游戏本体文件（可能为空目录或全部为受保护存档）".to_string());
    }
    if blocking_reason.is_none()
        && selected_mode == BodyUpdateMode::OverlayPatch
        && !local_body_present
    {
        blocking_reason = Some(
            "当前本地未安装旧版本体，无法应用增量补丁；请切换为「完整新版替换」直接安装新版"
                .to_string(),
        );
    }
    if blocking_reason.is_none() && selected_mode == BodyUpdateMode::FullReplace {
        if effective_exe_rel.is_empty() {
            blocking_reason = Some(
                "完整替换模式下未在源目录检测到可启动 .exe；如这是增量补丁包，请切换为「增量补丁覆盖」模式"
                    .to_string(),
            );
        } else if !resolved_source_dir.join(&effective_exe_rel).is_file() {
            blocking_reason = Some(format!(
                "指定的启动程序在源目录中不存在：{effective_exe_rel}"
            ));
        }
    }
    if blocking_reason.is_none() && !disk_space_ok {
        blocking_reason = disk_space_error.clone();
    }

    let can_apply = blocking_reason.is_none();
    let preview = BodyUpdatePreview {
        game_id: game.game_id,
        source_input: src_trimmed.to_string(),
        resolved_source_dir: resolved_source_dir.to_string_lossy().into_owned(),
        unwrapped_nested_dir,
        recommended_mode,
        selected_mode,
        target_dir: target_dir.to_string_lossy().into_owned(),
        local_body_present,
        current_executable_rel: current_exe_rel,
        detected_executable_rel,
        executable_changed,
        identity_warning,
        patch_alignment_warning,
        source_file_count: files_to_copy.len(),
        source_total_bytes,
        skipped_save_files,
        overwrite_file_count,
        added_file_count,
        new_portable_save_scopes,
        required_disk_bytes,
        disk_space_ok,
        disk_space_error,
        can_apply,
        blocking_reason,
    };

    Ok(PreparedSourcePlan {
        preview,
        target_dir,
        final_executable_rel: PathBuf::from(&effective_exe_rel),
        files_to_copy,
    })
}
