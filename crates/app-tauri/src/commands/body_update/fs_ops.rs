use super::{emit_progress, BodyUpdateProgressPayload};
use crate::error::AppErrorPayload;
use gamesaver_body_archive_ext::{
    atomic_swap_directory, remove_dir_all_readonly_safe, sibling_temp_path,
};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tauri::AppHandle;

fn clear_readonly_if_needed(path: &Path) {
    if let Ok(meta) = fs::metadata(path) {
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
            let _ = fs::set_permissions(path, perms);
        }
    }
}

fn progress_percent(
    base: u8,
    span: u64,
    done_bytes: u64,
    total_bytes: u64,
    done_files: usize,
    total_files: usize,
) -> u8 {
    let delta = done_bytes
        .saturating_mul(span)
        .checked_div(total_bytes)
        .unwrap_or_else(|| {
            (done_files as u64)
                .saturating_mul(span)
                .checked_div(total_files as u64)
                .unwrap_or(span)
        })
        .min(span) as u8;
    base.saturating_add(delta)
}

pub(super) fn execute_full_replace_fs(
    game_id: &str,
    target_dir: &Path,
    files: &[(PathBuf, String, u64)],
    total_bytes: u64,
    app: Option<&AppHandle>,
) -> Result<(), AppErrorPayload> {
    if let Some(parent) = target_dir.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| AppErrorPayload::internal(format!("创建托管库目录失败：{e}")))?;
    }
    let staging_dir = sibling_temp_path(target_dir, "gs_update");
    fs::create_dir_all(&staging_dir)
        .map_err(|e| AppErrorPayload::internal(format!("创建更新暂存目录失败：{e}")))?;

    let total_files = files.len();
    let mut done_bytes = 0u64;
    let mut last_emit = Instant::now();

    let copy_res: Result<(), std::io::Error> = (|| {
        for (idx, (src, rel, size)) in files.iter().enumerate() {
            let dst = staging_dir.join(rel.replace('/', std::path::MAIN_SEPARATOR_STR));
            if let Some(parent) = dst.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(src, &dst)?;
            done_bytes = done_bytes.saturating_add(*size);
            if idx + 1 == total_files || last_emit.elapsed() >= Duration::from_millis(120) {
                emit_progress(
                    app,
                    BodyUpdateProgressPayload {
                        game_id: game_id.to_string(),
                        phase: "copying".to_string(),
                        stage: format!("正在复制新版本体：{}/{} 文件", idx + 1, total_files),
                        done_files: idx + 1,
                        total_files,
                        done_bytes,
                        total_bytes,
                        percent: progress_percent(
                            15,
                            70,
                            done_bytes,
                            total_bytes,
                            idx + 1,
                            total_files,
                        ),
                    },
                );
                last_emit = Instant::now();
            }
        }
        Ok(())
    })();

    if let Err(err) = copy_res {
        let _ = remove_dir_all_readonly_safe(&staging_dir);
        return Err(AppErrorPayload::internal(format!(
            "复制新版游戏文件失败（原有游戏未受影响）：{err}"
        )));
    }

    emit_progress(
        app,
        BodyUpdateProgressPayload {
            game_id: game_id.to_string(),
            phase: "swapping".to_string(),
            stage: "正在原子切换新版游戏目录...".to_string(),
            done_files: total_files,
            total_files,
            done_bytes: total_bytes,
            total_bytes,
            percent: 88,
        },
    );

    if let Err(err) = atomic_swap_directory(&staging_dir, target_dir) {
        let _ = remove_dir_all_readonly_safe(&staging_dir);
        return Err(AppErrorPayload::internal(format!(
            "原子切换新版目录失败（已保持旧版完好）：{err}"
        )));
    }
    Ok(())
}

pub(super) fn execute_overlay_patch_fs(
    game_id: &str,
    target_dir: &Path,
    files: &[(PathBuf, String, u64)],
    total_bytes: u64,
    app: Option<&AppHandle>,
) -> Result<(usize, usize), AppErrorPayload> {
    let backup_dir = sibling_temp_path(target_dir, "gs_patch_bak");
    fs::create_dir_all(&backup_dir)
        .map_err(|e| AppErrorPayload::internal(format!("创建补丁回滚备份目录失败：{e}")))?;

    let mut backed_up: Vec<String> = Vec::new();
    let mut created_files: Vec<PathBuf> = Vec::new();
    let mut overwritten = 0usize;
    let mut added = 0usize;
    let mut done_bytes = 0u64;
    let total_files = files.len();
    let mut last_emit = Instant::now();

    let patch_res: Result<(), std::io::Error> = (|| {
        for (idx, (src, rel, size)) in files.iter().enumerate() {
            let rel_native = rel.replace('/', std::path::MAIN_SEPARATOR_STR);
            let dst = target_dir.join(&rel_native);
            if dst.is_file() {
                let bak = backup_dir.join(&rel_native);
                if let Some(parent) = bak.parent() {
                    fs::create_dir_all(parent)?;
                }
                fs::copy(&dst, &bak)?;
                backed_up.push(rel_native);
                clear_readonly_if_needed(&dst);
                overwritten += 1;
            } else {
                if let Some(parent) = dst.parent() {
                    fs::create_dir_all(parent)?;
                }
                created_files.push(dst.clone());
                added += 1;
            }
            fs::copy(src, &dst)?;
            done_bytes = done_bytes.saturating_add(*size);
            if idx + 1 == total_files || last_emit.elapsed() >= Duration::from_millis(120) {
                emit_progress(
                    app,
                    BodyUpdateProgressPayload {
                        game_id: game_id.to_string(),
                        phase: "patching".to_string(),
                        stage: format!("正在应用补丁文件：{}/{} 文件", idx + 1, total_files),
                        done_files: idx + 1,
                        total_files,
                        done_bytes,
                        total_bytes,
                        percent: progress_percent(
                            15,
                            75,
                            done_bytes,
                            total_bytes,
                            idx + 1,
                            total_files,
                        ),
                    },
                );
                last_emit = Instant::now();
            }
        }
        Ok(())
    })();

    if let Err(err) = patch_res {
        // 严格回滚：还原被覆写的旧文件并清理新增文件，确保绝不留下半残目录
        for rel_native in backed_up.iter().rev() {
            let bak = backup_dir.join(rel_native);
            let dst = target_dir.join(rel_native);
            if bak.is_file() {
                clear_readonly_if_needed(&dst);
                let _ = fs::copy(&bak, &dst);
            }
        }
        for created in created_files.iter().rev() {
            clear_readonly_if_needed(created);
            let _ = fs::remove_file(created);
        }
        let _ = remove_dir_all_readonly_safe(&backup_dir);
        return Err(AppErrorPayload::internal(format!(
            "应用补丁失败，已自动回滚至更新前状态：{err}"
        )));
    }

    let _ = remove_dir_all_readonly_safe(&backup_dir);
    Ok((overwritten, added))
}
