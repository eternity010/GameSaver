mod fs_ops;
mod planner;

use crate::commands::covers::{
    find_custom_cover_path, resolve_cover_bytes, write_cover_bytes_unchecked,
};
use crate::error::AppErrorPayload;
use crate::events::{emit_event, EVENT_BODY_UPDATE_PROGRESS, EVENT_VAULT_WORKSPACE_CHANGED};
use crate::state::DesktopAppState;
use fs_ops::{execute_full_replace_fs, execute_overlay_patch_fs};
use gamesaver_rule_engine::{discover_portable_relative_scopes, merge_unique_scopes};
use gamesaver_save_vault::{CommitSnapshotRequest, SnapshotKind};
use planner::build_update_plan;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, State};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BodyUpdateMode {
    FullReplace,
    OverlayPatch,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BodyUpdatePreview {
    pub game_id: String,
    pub source_input: String,
    pub resolved_source_dir: String,
    pub unwrapped_nested_dir: bool,
    pub recommended_mode: BodyUpdateMode,
    pub selected_mode: BodyUpdateMode,
    pub target_dir: String,
    pub local_body_present: bool,
    pub current_executable_rel: String,
    pub detected_executable_rel: Option<String>,
    pub executable_changed: bool,
    pub identity_warning: Option<String>,
    pub patch_alignment_warning: Option<String>,
    pub source_file_count: usize,
    pub source_total_bytes: u64,
    pub skipped_save_files: usize,
    pub overwrite_file_count: usize,
    pub added_file_count: usize,
    pub new_portable_save_scopes: Vec<String>,
    pub required_disk_bytes: u64,
    pub disk_space_ok: bool,
    pub disk_space_error: Option<String>,
    pub can_apply: bool,
    pub blocking_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BodyUpdateApplyRequest {
    pub source_path: String,
    pub mode: BodyUpdateMode,
    pub executable_rel_override: Option<String>,
    pub new_display_name: Option<String>,
    #[serde(default)]
    pub confirm_identity_mismatch: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BodyUpdateReport {
    pub game_id: String,
    pub mode: BodyUpdateMode,
    pub target_dir: String,
    pub executable_rel: String,
    pub display_name: String,
    pub copied_files: usize,
    pub overwritten_files: usize,
    pub added_files: usize,
    pub skipped_save_files: usize,
    pub total_bytes_written: u64,
    pub safety_snapshot_id: Option<String>,
    pub saves_restored: bool,
    pub merged_portable_scopes: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct BodyUpdateProgressPayload {
    pub game_id: String,
    pub phase: String,
    pub stage: String,
    pub done_files: usize,
    pub total_files: usize,
    pub done_bytes: u64,
    pub total_bytes: u64,
    pub percent: u8,
}

pub(super) fn emit_progress(app: Option<&AppHandle>, payload: BodyUpdateProgressPayload) {
    if let Some(handle) = app {
        emit_event(handle, EVENT_BODY_UPDATE_PROGRESS, payload);
    }
}

pub fn preview_body_update_inner(
    state: &DesktopAppState,
    game_id: &str,
    source_path: &str,
    mode_override: Option<BodyUpdateMode>,
) -> Result<BodyUpdatePreview, AppErrorPayload> {
    Ok(build_update_plan(state, game_id, source_path, mode_override, None)?.preview)
}

pub async fn apply_body_update_inner(
    app: Option<&AppHandle>,
    state: &DesktopAppState,
    game_id: &str,
    req: BodyUpdateApplyRequest,
) -> Result<BodyUpdateReport, AppErrorPayload> {
    let _game_lock = state.try_lock_game_op(game_id, "更新游戏本体")?;
    let plan = build_update_plan(
        state,
        game_id,
        &req.source_path,
        Some(req.mode),
        req.executable_rel_override.as_deref(),
    )?;

    if !plan.preview.can_apply {
        return Err(AppErrorPayload::validation(
            plan.preview
                .blocking_reason
                .unwrap_or_else(|| "当前不满足更新条件".to_string()),
        ));
    }
    if plan.preview.identity_warning.is_some() && !req.confirm_identity_mismatch {
        return Err(AppErrorPayload::validation(
            "检测到启动程序或游戏标识变化，请勾选确认这是同一款游戏的新版本后再继续",
        ));
    }

    let game_before = state.vault.get_game(game_id)?;
    let total_files = plan.files_to_copy.len();
    let total_bytes = plan.preview.source_total_bytes;

    // 1. 保留封面（若尚无持久化自定义封面，更新前先从旧目录提取缓存，防止替换后丢失）
    if plan.preview.local_body_present && find_custom_cover_path(state, game_id).is_none() {
        if let Some((_, bytes, "game_dir")) = resolve_cover_bytes(state, &game_before) {
            let _ = write_cover_bytes_unchecked(state, game_id, &bytes);
        }
    }

    // 2. 更新前自动存档保护（仅当本地本体存在且工作区有未提交变更或尚无首份快照时）
    emit_progress(
        app,
        BodyUpdateProgressPayload {
            game_id: game_id.to_string(),
            phase: "protecting".to_string(),
            stage: "正在为当前存档创建更新前安全快照...".to_string(),
            done_files: 0,
            total_files,
            done_bytes: 0,
            total_bytes,
            percent: 5,
        },
    );

    let mut safety_snapshot_id = None;
    if plan.preview.local_body_present && state.vault.get_active_rule(game_id).is_ok() {
        let diff = state.vault.inspect_workspace_diff(game_id)?;
        if diff.has_changes || game_before.head_snapshot_id.is_none() {
            let device_id = state.device_identity().device_id;
            if let Some(snap) = state.vault.commit_snapshot(CommitSnapshotRequest {
                game_id: game_id.to_string(),
                kind: SnapshotKind::PreRestore,
                device_id,
                note: Some("更新本地游戏本体前自动存档保护".to_string()),
                skip_if_unchanged: true,
                pinned: false,
            })? {
                safety_snapshot_id = Some(snap.snapshot_id);
            }
        }
    }

    // 3. 在阻塞线程池中执行原子替换或可回滚增量补丁（默认完整保留用户下载的原源目录不动）
    let mode = req.mode;
    let target_dir_clone = plan.target_dir.clone();
    let files_clone = plan.files_to_copy;
    let game_id_owned = game_id.to_string();
    let app_cloned = app.cloned();
    let (overwritten_files, added_files) = tokio::task::spawn_blocking(move || match mode {
        BodyUpdateMode::FullReplace => {
            execute_full_replace_fs(
                &game_id_owned,
                &target_dir_clone,
                &files_clone,
                total_bytes,
                app_cloned.as_ref(),
            )?;
            Ok::<(usize, usize), AppErrorPayload>((0, files_clone.len()))
        }
        BodyUpdateMode::OverlayPatch => execute_overlay_patch_fs(
            &game_id_owned,
            &target_dir_clone,
            &files_clone,
            total_bytes,
            app_cloned.as_ref(),
        ),
    })
    .await
    .map_err(|e| AppErrorPayload::internal(format!("执行更新线程异常：{e}")))??;

    // 4. 更新数据库路径与启动器 + 可选重命名 + 增量合并新增便携存档目录
    emit_progress(
        app,
        BodyUpdateProgressPayload {
            game_id: game_id.to_string(),
            phase: "restoring".to_string(),
            stage: "正在回填受保护存档并同步守护清单...".to_string(),
            done_files: total_files,
            total_files,
            done_bytes: total_bytes,
            total_bytes,
            percent: 94,
        },
    );

    let updated_game = state.vault.update_game_managed_install(
        game_id,
        &plan.target_dir,
        Some(&plan.final_executable_rel),
        "managed_body",
    )?;
    // 本地更新后清除旧的云端版本锚点（若随后勾选了自动上传，上传完成会自动写入新 version_id）
    let _ = state.vault.set_installed_body_meta(game_id, None);
    let mut final_display_name = updated_game.display_name;
    if let Some(new_name) = req
        .new_display_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if new_name != final_display_name {
            let renamed = state.vault.rename_game(game_id, new_name)?;
            final_display_name = renamed.display_name;
        }
    }

    let mut merged_portable_scopes = Vec::new();
    if mode == BodyUpdateMode::FullReplace {
        let portable = discover_portable_relative_scopes(&plan.target_dir);
        if !portable.scopes.is_empty() {
            if let Ok(mut active_rule) = state.vault.get_active_rule(game_id) {
                merged_portable_scopes = merge_unique_scopes(&mut active_rule, portable.scopes);
                if !merged_portable_scopes.is_empty() {
                    let _ = state.vault.set_active_rule(game_id, active_rule);
                }
            }
        }
    }

    // 5. 完整替换后将受保护存档回填回新版 <gameRoot>（补丁模式已跳过受保护路径，原存档未被触碰）
    let mut saves_restored = false;
    if mode == BodyUpdateMode::FullReplace && state.vault.get_active_rule(game_id).is_ok() {
        let restore_id = safety_snapshot_id
            .clone()
            .or_else(|| game_before.head_snapshot_id.clone());
        if let Some(snap_id) = restore_id {
            let device_id = state.device_identity().device_id;
            state
                .vault
                .restore_snapshot_for_fresh_install(game_id, &snap_id, &device_id)?;
            saves_restored = true;
        }
    }

    // 6. 刷新 Daemon ETW Watchlist 并广播工作区刷新事件
    state.sync_daemon_watchlist();
    if let Some(handle) = app {
        if let Ok(latest) = state.vault.get_game(game_id) {
            emit_event(
                handle,
                EVENT_VAULT_WORKSPACE_CHANGED,
                serde_json::json!({
                    "gameId": latest.game_id,
                    "headSnapshotId": latest.head_snapshot_id.unwrap_or_default(),
                    "activeBranch": latest.active_branch,
                }),
            );
        }
    }

    emit_progress(
        app,
        BodyUpdateProgressPayload {
            game_id: game_id.to_string(),
            phase: "done".to_string(),
            stage: "游戏本体更新完成".to_string(),
            done_files: total_files,
            total_files,
            done_bytes: total_bytes,
            total_bytes,
            percent: 100,
        },
    );

    Ok(BodyUpdateReport {
        game_id: game_id.to_string(),
        mode,
        target_dir: plan.target_dir.to_string_lossy().into_owned(),
        executable_rel: plan.final_executable_rel.to_string_lossy().replace('\\', "/"),
        display_name: final_display_name,
        copied_files: total_files,
        overwritten_files,
        added_files,
        skipped_save_files: plan.preview.skipped_save_files,
        total_bytes_written: total_bytes,
        safety_snapshot_id,
        saves_restored,
        merged_portable_scopes,
    })
}

#[tauri::command]
pub fn library_preview_body_update(
    state: State<'_, DesktopAppState>,
    game_id: String,
    source_path: String,
    mode_override: Option<BodyUpdateMode>,
) -> Result<BodyUpdatePreview, AppErrorPayload> {
    preview_body_update_inner(&state, &game_id, &source_path, mode_override)
}

#[tauri::command]
pub async fn library_apply_body_update(
    app: AppHandle,
    state: State<'_, DesktopAppState>,
    game_id: String,
    request: BodyUpdateApplyRequest,
) -> Result<BodyUpdateReport, AppErrorPayload> {
    apply_body_update_inner(Some(&app), &state, &game_id, request).await
}
