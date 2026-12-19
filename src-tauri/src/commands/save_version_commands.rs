use crate::{
    app_state::AppState,
    commands::run_blocking,
    domain::{
        compare_created_at, GameLifecycle, SaveProfile, SaveVersion, TaskCategory, TaskStatus,
    },
    repositories::{save_repository::RestorePlan, GameRepository, SaveRepository},
    services::{GameLibraryService, TaskService},
};
use std::path::Path;
use tauri::{AppHandle, Manager, State};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};

/// 立即把当前磁盘上的受保护存档提交为一个新的本地版本（若无变化返回 `None`）。
///
/// 适用场景：用户在软件外游玩、手动修改存档、或调整存档规则后，无需重新启动再退出游戏
/// 即可一键将磁盘上的最新进度收入版本库，并随后同步到云端。
#[tauri::command]
pub async fn backup_save_now(app: AppHandle, game_uid: String) -> Result<Option<String>, String> {
    run_blocking(move || {
        let app_data_dir = app
            .path()
            .app_data_dir()
            .map_err(|err| format!("解析应用数据目录失败：{err}"))?;
        let state = app.state::<AppState>();
        backup_save_now_in(&app_data_dir, state.inner(), &game_uid)
    })
    .await
}

pub fn backup_save_now_in(
    app_data_dir: &Path,
    state: &AppState,
    game_uid: &str,
) -> Result<Option<String>, String> {
    let game_uid = game_uid.trim().to_string();
    reserve_maintenance(state, &game_uid)?;
    struct MaintenanceGuard<'a> {
        state: &'a AppState,
        game_uid: String,
    }
    impl Drop for MaintenanceGuard<'_> {
        fn drop(&mut self) {
            release_maintenance(self.state, &self.game_uid);
        }
    }
    let _guard = MaintenanceGuard {
        state,
        game_uid: game_uid.clone(),
    };

    let (game, profile, latest) = {
        let store = state
            .store
            .lock()
            .map_err(|_| "lock GameSaver store failed".to_string())?;
        let game =
            GameLibraryService::find(&store, &game_uid).ok_or_else(|| "游戏不存在".to_string())?;
        if !matches!(game.lifecycle, GameLifecycle::Active) {
            return Err("游戏尚未完成设置".to_string());
        }
        let profile = store
            .save_profiles
            .iter()
            .find(|profile| {
                game.save_profile_id.as_deref() == Some(profile.profile_id.as_str())
                    && profile.game_uid == game_uid
                    && profile.enabled
            })
            .cloned()
            .ok_or_else(|| "存档保护配置不存在".to_string())?;
        let latest = game
            .latest_save_version_id
            .as_ref()
            .and_then(|id| {
                store
                    .save_versions
                    .iter()
                    .find(|version| version.game_uid == game_uid && &version.version_id == id)
            })
            .cloned();
        (game, profile, latest)
    };

    SaveRepository::ensure_no_pending_restore_in(app_data_dir, &game_uid)?;
    let Some(version) = SaveRepository::commit_in(state, &game, &profile, latest.as_ref(), |_, _| {})?
    else {
        return Ok(None);
    };
    let pending = version.clone();
    let version_id = version.version_id.clone();
    let pruned = match state.with_store_mut(|candidate| {
        let Some(game_record) = candidate
            .games
            .iter_mut()
            .find(|item| item.game_uid == game_uid)
        else {
            return Err("游戏记录不存在".to_string());
        };
        candidate.save_versions.push(version);
        game_record.latest_save_version_id = Some(version_id.clone());
        let keep_versions = game_record
            .save_profile_id
            .as_deref()
            .and_then(|pid| {
                candidate
                    .save_profiles
                    .iter()
                    .find(|p| p.game_uid == game_uid && p.profile_id == pid && p.enabled)
                    .map(|p| p.keep_versions)
            })
            .unwrap_or(profile.keep_versions);
        let pruned =
            SaveRepository::prune_game_save_versions(candidate, &game_uid, keep_versions);
        GameRepository::persist_in(app_data_dir, candidate)?;
        Ok(pruned)
    }) {
        Ok(pruned) => pruned,
        Err(error) => {
            crate::repositories::release_pending_objects(&pending);
            return Err(error);
        }
    };
    if let Some(versions) = pruned.as_ref() {
        if let Err(error) = SaveRepository::collect_garbage_in(state, versions) {
            crate::logging::warn(format!(
                "手动备份后回收旧存档对象失败（不影响新版本落盘）：game_uid={game_uid} error={error}"
            ));
        }
    }
    crate::repositories::release_pending_objects(&pending);
    Ok(Some(version_id))
}

#[tauri::command]
pub fn restore_save_version(
    app: AppHandle,
    state: State<AppState>,
    game_uid: String,
    version_id: String,
) -> Result<String, String> {
    let game_uid = game_uid.trim().to_string();
    let version_id = version_id.trim().to_string();
    reserve_maintenance(&state, &game_uid)?;
    let (game, profile, version, latest) =
        match load_version_context(&state, &game_uid, &version_id) {
            Ok(value) => value,
            Err(error) => {
                release_maintenance(&state, &game_uid);
                return Err(error);
            }
        };
    let task_id = match TaskService::create(
        &state,
        "restore_save_version",
        TaskCategory::SaveRestore,
        Some(game_uid.clone()),
        "准备恢复保存版本",
    ) {
        Ok(task_id) => task_id,
        Err(error) => {
            release_maintenance(&state, &game_uid);
            return Err(error);
        }
    };
    let app_handle = app.clone();
    let task_id_for_thread = task_id.clone();
    std::thread::spawn(move || {
        let result = restore_version_task(
            &app_handle,
            &task_id_for_thread,
            &game,
            &profile,
            &version,
            latest.as_ref(),
        );
        let state = app_handle.state::<AppState>();
        release_maintenance(&state, &game_uid);
        match result {
            Ok(summary) => {
                // 移除了当前存在、但该版本里没有的存档文件时，在终态文案里说出来；
                // 数量为 0 就不加这句，免得每条恢复任务都拖着「移除了 0 个文件」。
                let removed = summary
                    .get("removedFileCount")
                    .and_then(|value| value.as_u64())
                    .unwrap_or(0);
                let message = if removed == 0 {
                    "保存版本恢复完成".to_string()
                } else {
                    format!("保存版本恢复完成，移除了 {removed} 个该版本不包含的存档文件")
                };
                TaskService::finish(
                    &state,
                    &task_id_for_thread,
                    TaskStatus::Success,
                    100,
                    &message,
                    Some(summary),
                    None,
                )
            }
            Err(error) => TaskService::finish(
                &state,
                &task_id_for_thread,
                if error == "任务已取消" { TaskStatus::Cancelled } else { TaskStatus::Failed },
                100,
                if error == "任务已取消" { "已取消恢复存档" } else { "保存版本恢复失败" },
                None,
                (error != "任务已取消").then_some(error),
            ),
        }
    });
    Ok(task_id)
}

#[tauri::command]
pub fn delete_save_version(
    app: AppHandle,
    state: State<AppState>,
    game_uid: String,
    version_id: String,
) -> Result<String, String> {
    let game_uid = game_uid.trim().to_string();
    let version_id = version_id.trim().to_string();
    ensure_version_exists(&state, &game_uid, &version_id)?;
    reserve_maintenance(&state, &game_uid)?;
    let task_id = match TaskService::create(
        &state,
        "delete_save_version",
        TaskCategory::Maintenance,
        Some(game_uid.clone()),
        "准备删除保存版本",
    ) {
        Ok(task_id) => task_id,
        Err(error) => {
            release_maintenance(&state, &game_uid);
            return Err(error);
        }
    };
    let app_handle = app.clone();
    let task_id_for_thread = task_id.clone();
    std::thread::spawn(move || {
        let result = delete_versions_task(
            &app_handle,
            &task_id_for_thread,
            &game_uid,
            std::slice::from_ref(&version_id),
        );
        let state = app_handle.state::<AppState>();
        release_maintenance(&state, &game_uid);
        match result {
            Ok(summary) => {
                let message = if summary.get("garbageCollectionError").is_some() {
                    "保存版本已删除，但对象回收未完成"
                } else {
                    "保存版本已删除"
                };
                TaskService::finish(
                    &state,
                    &task_id_for_thread,
                    TaskStatus::Success,
                    100,
                    message,
                    Some(summary),
                    None,
                )
            }
            Err(error) => TaskService::finish(
                &state,
                &task_id_for_thread,
                TaskStatus::Failed,
                100,
                "删除保存版本失败",
                None,
                Some(error),
            ),
        }
    });
    Ok(task_id)
}

#[tauri::command]
pub fn prune_save_versions(
    app: AppHandle,
    state: State<AppState>,
    game_uid: String,
    keep_versions: usize,
) -> Result<String, String> {
    let game_uid = game_uid.trim().to_string();
    if keep_versions == 0 {
        return Err("至少保留一个保存版本".to_string());
    }
    let version_ids = versions_to_remove(&state, &game_uid, keep_versions)?;
    if version_ids.is_empty() {
        return Err("没有需要清理的保存版本".to_string());
    }
    reserve_maintenance(&state, &game_uid)?;
    let task_id = match TaskService::create(
        &state,
        "prune_save_versions",
        TaskCategory::Maintenance,
        Some(game_uid.clone()),
        "准备清理旧保存版本",
    ) {
        Ok(task_id) => task_id,
        Err(error) => {
            release_maintenance(&state, &game_uid);
            return Err(error);
        }
    };
    let app_handle = app.clone();
    let task_id_for_thread = task_id.clone();
    std::thread::spawn(move || {
        let result =
            delete_versions_task(&app_handle, &task_id_for_thread, &game_uid, &version_ids);
        let state = app_handle.state::<AppState>();
        release_maintenance(&state, &game_uid);
        match result {
            Ok(summary) => {
                let message = if summary.get("garbageCollectionError").is_some() {
                    "旧保存版本已清理，但对象回收未完成"
                } else {
                    "旧保存版本已清理"
                };
                TaskService::finish(
                    &state,
                    &task_id_for_thread,
                    TaskStatus::Success,
                    100,
                    message,
                    Some(summary),
                    None,
                )
            }
            Err(error) => TaskService::finish(
                &state,
                &task_id_for_thread,
                TaskStatus::Failed,
                100,
                "清理旧保存版本失败",
                None,
                Some(error),
            ),
        }
    });
    Ok(task_id)
}

fn restore_version_task(
    app: &AppHandle,
    task_id: &str,
    game: &crate::domain::Game,
    profile: &SaveProfile,
    version: &SaveVersion,
    latest: Option<&SaveVersion>,
) -> Result<serde_json::Value, String> {
    let data_dir = app
        .path()
        .app_data_dir()
        .map_err(|err| format!("解析应用数据目录失败：{err}"))?;
    restore_version_task_in(
        &data_dir,
        app.state::<AppState>().inner(),
        task_id,
        game,
        profile,
        version,
        latest,
        |plan| confirm_restore_targets(app, game, plan),
    )
}

pub fn restore_version_task_in(
    app_data_dir: &Path,
    state: &AppState,
    task_id: &str,
    game: &crate::domain::Game,
    profile: &SaveProfile,
    version: &SaveVersion,
    latest: Option<&SaveVersion>,
    confirm_targets: impl FnOnce(&RestorePlan) -> Result<(), String>,
) -> Result<serde_json::Value, String> {
    ensure_maintenance_allowed(state, &game.game_uid)?;
    SaveRepository::ensure_no_pending_restore_in(app_data_dir, &game.game_uid)?;
    TaskService::update(
        state,
        task_id,
        TaskStatus::Running,
        2,
        "正在确认存档恢复范围",
        None,
    );
    let plan = SaveRepository::plan_restore_in(state, game, profile, version)?;
    confirm_targets(&plan)?;
    ensure_maintenance_allowed(state, &game.game_uid)?;
    TaskService::update(
        state,
        task_id,
        TaskStatus::Running,
        5,
        "正在保护当前存档",
        None,
    );
    let protected = SaveRepository::commit_in(state, game, profile, latest, |progress, message| {
        TaskService::update(
            state,
            task_id,
            TaskStatus::Running,
            5 + progress / 4,
            message,
            None,
        );
    })?;
    let pending_protected = protected.clone();
    if let Some(protected) = protected {
        let result = state.with_store_mut(|candidate| {
            let protected_id = protected.version_id.clone();
            candidate.save_versions.push(protected);

            let Some(game_record) = candidate
                .games
                .iter_mut()
                .find(|item| item.game_uid == game.game_uid)
            else {
                return Err("游戏记录不存在".to_string());
            };
            // 先把即将保护的版本设为当前本地基线，再剪枝。否则剪枝只能看到恢复前的
            // latest，可能额外保留一版已经不再代表磁盘内容的旧版本。
            game_record.latest_save_version_id = Some(protected_id);

            let pruned = SaveRepository::prune_game_save_versions_preserving(
                candidate,
                &game.game_uid,
                profile.keep_versions,
                &[version.version_id.as_str()],
            );
            GameRepository::persist_in(app_data_dir, candidate)?;
            Ok(pruned)
        });
        match result {
            // 持久化已成功，此时回收旧对象才安全；顺序不可颠倒，见
            // SaveRepository::prune_game_save_versions。
            Ok(pruned) => {
                if let Some(versions) = pruned.as_ref() {
                    let _ = SaveRepository::collect_garbage_in(state, versions);
                }
            }
            Err(error) => {
                if let Some(version) = pending_protected.as_ref() {
                    crate::repositories::release_pending_objects(version);
                }
                return Err(error);
            }
        }
    }
    if let Some(version) = pending_protected.as_ref() {
        crate::repositories::release_pending_objects(version);
    }
    TaskService::update(
        state,
        task_id,
        TaskStatus::Running,
        35,
        "当前存档已保护，正在校验目标版本",
        None,
    );
    let receipt = SaveRepository::restore_confirmed_in(
        app_data_dir,
        state,
        game,
        profile,
        plan,
        pending_protected.as_ref().or(latest),
        |progress, message| {
            TaskService::update(
                state,
                task_id,
                TaskStatus::Running,
                35 + (u16::from(progress) * 3 / 5) as u8,
                message,
                None,
            );
        },
    )?;
    // 恢复会把「当前存在、但目标版本里没有」的受保护文件移除掉（见 `RestoreReceipt`）。
    // 在 receipt 被 move 进闭包之前先把数量取出来，交给任务摘要与终态文案 —— 别让它静默
    // 发生（存档管理审查 V10）。
    let removed_file_count = receipt.removed_paths().len();
    state.with_store_mut(|candidate| {
        let Some(game_record) = candidate
            .games
            .iter_mut()
            .find(|item| item.game_uid == game.game_uid)
        else {
            return Err(match SaveRepository::rollback_restore(receipt) {
                Ok(()) => "游戏记录不存在，已回滚存档恢复".to_string(),
                Err(error) => format!("游戏记录不存在，且存档回滚失败：{error}"),
            });
        };
        game_record.latest_save_version_id = Some(version.version_id.clone());
        receipt.record_commit(candidate);
        if let Err(error) = GameRepository::persist_in(app_data_dir, candidate) {
            return Err(match SaveRepository::rollback_restore(receipt) {
                Ok(()) => format!("保存恢复结果失败，已回滚存档：{error}"),
                Err(rollback_error) => {
                    format!("保存恢复结果失败，且存档回滚失败：{error}；{rollback_error}")
                }
            });
        }
        SaveRepository::finalize_restore(receipt, candidate);
        Ok(())
    })?;
    Ok(serde_json::json!({
        "versionId": version.version_id,
        "createdAt": version.created_at,
        "removedFileCount": removed_file_count,
    }))
}

pub fn format_restore_confirmation_message(
    game: &crate::domain::Game,
    plan: &RestorePlan,
) -> String {
    let targets = plan.targets()
        .map(|path| format!("• {}", path.display()))
        .collect::<Vec<_>>()
        .join("\n");
    let (written, removed) = plan.file_counts();
    let mut warning = String::new();
    if plan.unmatched_deletions > 0 {
        warning.push_str(&format!(
            "\n另有 {} 条删除记录无法匹配当前范围，将跳过。",
            plan.unmatched_deletions
        ));
    }
    if plan.excluded_entries > 0 {
        warning.push_str(&format!(
            "\n有 {} 条历史记录命中当前排除规则，将跳过，不覆盖或删除对应文件。",
            plan.excluded_entries
        ));
    }
    format!(
        "将恢复「{}」的存档。\n\n目标目录：\n{targets}\n\n写入 {written} 个文件，移除 {removed} 个目标版本不包含的受保护文件。{warning}\n确认后会先保护当前存档，再开始恢复。",
        game.display_name
    )
}

pub(crate) fn confirm_restore_targets(
    app: &AppHandle,
    game: &crate::domain::Game,
    plan: &RestorePlan,
) -> Result<(), String> {
    let dialog = app
        .dialog()
        .message(format_restore_confirmation_message(game, plan))
        .title("确认存档恢复目标")
        .kind(MessageDialogKind::Warning)
        .buttons(MessageDialogButtons::OkCancel);
    let dialog = match app.get_webview_window("main") {
        Some(window) => dialog.parent(&window),
        None => dialog,
    };
    if dialog.blocking_show() { Ok(()) } else { Err("任务已取消".to_string()) }
}

fn delete_versions_task(
    app: &AppHandle,
    task_id: &str,
    game_uid: &str,
    version_ids: &[String],
) -> Result<serde_json::Value, String> {
    let data_dir = app
        .path()
        .app_data_dir()
        .map_err(|err| format!("解析应用数据目录失败：{err}"))?;
    delete_versions_task_in(
        &data_dir,
        app.state::<AppState>().inner(),
        task_id,
        game_uid,
        version_ids,
    )
}

pub fn delete_versions_task_in(
    app_data_dir: &Path,
    state: &AppState,
    task_id: &str,
    game_uid: &str,
    version_ids: &[String],
) -> Result<serde_json::Value, String> {
    ensure_maintenance_allowed(state, game_uid)?;
    TaskService::update(
        state,
        task_id,
        TaskStatus::Running,
        25,
        "正在更新保存版本清单",
        None,
    );
    let versions = state.with_store_mut(|candidate| {
        let latest_id = candidate
            .games
            .iter()
            .find(|game| game.game_uid == game_uid)
            .and_then(|game| game.latest_save_version_id.as_deref());
        if latest_id.is_some_and(|latest| version_ids.iter().any(|id| id == latest)) {
            return Err("不能删除当前本地存档对应的版本，请先恢复其他版本".to_string());
        }
        let before = candidate.save_versions.len();
        candidate.save_versions.retain(|version| {
            !(version.game_uid == game_uid
                && version_ids.iter().any(|id| id == &version.version_id))
        });
        if candidate.save_versions.len() == before {
            return Err("保存版本不存在".to_string());
        }
        if !candidate.games.iter().any(|game| game.game_uid == game_uid) {
            return Err("游戏不存在".to_string());
        }
        // 删掉的可能正是 `latest_save_version_id` 指向的那一版。这里用共用方法修复，
        // 而不是无条件改写成最新一版：指针若仍指向现存版本（典型情形是刚恢复过某个旧
        // 版本）就应当保留 —— 它代表本地当前内容，改写成最新一版会让下一次游戏退出
        // 白多出一个版本（存档管理审查 V5 / AppStore::repair_latest_save_version_id）。
        candidate.repair_latest_save_version_id(game_uid);
        GameRepository::persist_in(app_data_dir, candidate)?;
        Ok(candidate.save_versions.clone())
    })?;
    TaskService::update(
        state,
        task_id,
        TaskStatus::Running,
        70,
        "正在回收不再引用的存档对象",
        None,
    );
    let mut summary =
        serde_json::json!({ "removedVersions": version_ids.len(), "removedObjects": 0 });
    match SaveRepository::collect_garbage_in(state, &versions) {
        Ok(removed_objects) => summary["removedObjects"] = serde_json::json!(removed_objects),
        Err(error) => summary["garbageCollectionError"] = serde_json::json!(error),
    }
    Ok(summary)
}

pub fn load_version_context(
    state: &AppState,
    game_uid: &str,
    version_id: &str,
) -> Result<
    (
        crate::domain::Game,
        SaveProfile,
        SaveVersion,
        Option<SaveVersion>,
    ),
    String,
> {
    let store = state
        .store
        .lock()
        .map_err(|_| "lock GameSaver store failed".to_string())?;
    let game =
        GameLibraryService::find(&store, game_uid).ok_or_else(|| "游戏不存在".to_string())?;
    if !matches!(game.lifecycle, GameLifecycle::Active) {
        return Err("游戏尚未完成设置".to_string());
    }
    let profile = store
        .save_profiles
        .iter()
        .find(|profile| {
            game.save_profile_id.as_deref() == Some(profile.profile_id.as_str())
                && profile.game_uid == game_uid
                && profile.enabled
        })
        .cloned()
        .ok_or_else(|| "存档保护配置不存在".to_string())?;
    let version = store
        .save_versions
        .iter()
        .find(|version| version.version_id == version_id && version.game_uid == game_uid)
        .cloned()
        .ok_or_else(|| "保存版本不存在".to_string())?;
    let latest = game
        .latest_save_version_id
        .as_ref()
        .and_then(|id| {
            store
                .save_versions
                .iter()
                .find(|version| version.game_uid == game_uid && &version.version_id == id)
        })
        .cloned();
    Ok((game, profile, version, latest))
}

pub fn ensure_version_exists(state: &AppState, game_uid: &str, version_id: &str) -> Result<(), String> {
    let store = state
        .store
        .lock()
        .map_err(|_| "lock GameSaver store failed".to_string())?;
    if !store.games.iter().any(|game| game.game_uid == game_uid) {
        return Err("游戏不存在".to_string());
    }
    let game = store
        .games
        .iter()
        .find(|game| game.game_uid == game_uid)
        .ok_or_else(|| "游戏不存在".to_string())?;
    if !store
        .save_versions
        .iter()
        .any(|version| version.game_uid == game_uid && version.version_id == version_id)
    {
        return Err("保存版本不存在".to_string());
    }
    if game.latest_save_version_id.as_deref() == Some(version_id) {
        return Err("不能删除当前本地存档对应的版本，请先恢复其他版本".to_string());
    }
    Ok(())
}

pub fn versions_to_remove(
    state: &AppState,
    game_uid: &str,
    keep_versions: usize,
) -> Result<Vec<String>, String> {
    let store = state
        .store
        .lock()
        .map_err(|_| "lock GameSaver store failed".to_string())?;
    if !store.games.iter().any(|game| game.game_uid == game_uid) {
        return Err("游戏不存在".to_string());
    }
    let mut versions = store
        .save_versions
        .iter()
        .filter(|version| version.game_uid == game_uid)
        .collect::<Vec<_>>();
    versions.sort_by(|left, right| {
        compare_created_at(&right.created_at, &left.created_at)
            .then(right.version_id.cmp(&left.version_id))
    });
    let latest_id = store
        .games
        .iter()
        .find(|game| game.game_uid == game_uid)
        .and_then(|game| game.latest_save_version_id.as_deref());
    Ok(versions
        .into_iter()
        .skip(keep_versions)
        .filter(|version| Some(version.version_id.as_str()) != latest_id)
        .map(|version| version.version_id.clone())
        .collect())
}

fn ensure_maintenance_allowed(state: &AppState, game_uid: &str) -> Result<(), String> {
    if state
        .running_games
        .lock()
        .map_err(|_| "lock running game state failed".to_string())?
        .contains_key(game_uid)
    {
        return Err("游戏运行中，暂时不能操作保存版本".to_string());
    }
    Ok(())
}

pub fn reserve_maintenance(state: &AppState, game_uid: &str) -> Result<(), String> {
    if state
        .running_games
        .lock()
        .map_err(|_| "lock running game state failed".to_string())?
        .contains_key(game_uid)
    {
        return Err("游戏运行中，暂时不能操作保存版本".to_string());
    }
    state.claim_operation(game_uid, "该游戏已有存档版本操作正在进行")
}

pub fn release_maintenance(state: &AppState, game_uid: &str) {
    state.release_operation(&AppState::game_operation_key(game_uid));
}
