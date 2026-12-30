use crate::commands::catalog_sync::publish_catalog_and_covers_if_changed;
use crate::commands::dto::{
    RemoteConfigInput, RemoteHealthView, SyncRemoteSummary, UnlockE2eResult,
};
use crate::error::AppErrorPayload;
use crate::events::{
    emit_event, EVENT_SYNC_COMPLETED, EVENT_SYNC_CONFLICT_DETECTED, EVENT_SYNC_TRANSFER_PROGRESS,
};
use crate::state::{ActiveRemoteClient, DesktopAppState};
use gamesaver_save_vault::SyncRemoteRecord;
use gamesaver_sync_engine::{
    init_or_open_remote_repo, ConflictComparisonView, ConflictResolutionChoice,
    ConflictResolutionResult, DagRelation, KdfParams, RepoMetadata, SyncCoordinator,
    SyncExecutionOutcome, SyncExecutionReport, SyncStageProgressFn, SyncStatusReport,
};
use std::sync::Arc;
use tauri::{AppHandle, Manager, State};

#[tauri::command]
pub fn sync_list_remotes(
    state: State<'_, DesktopAppState>,
) -> Result<Vec<SyncRemoteSummary>, AppErrorPayload> {
    let records = state.vault.list_sync_remotes()?;
    let active = state.active_remotes.lock().unwrap();
    Ok(records
        .into_iter()
        .map(|r| {
            let unlocked = !r.e2e_enabled
                || active
                    .get(&r.remote_id)
                    .map(|a| a.e2e_unlocked)
                    .unwrap_or(false);
            SyncRemoteSummary {
                remote_id: r.remote_id,
                name: r.name,
                driver: r.driver,
                e2e_enabled: r.e2e_enabled,
                e2e_unlocked: unlocked,
                enabled: r.enabled,
            }
        })
        .collect())
}

#[tauri::command]
pub fn sync_save_remote(
    state: State<'_, DesktopAppState>,
    input: RemoteConfigInput,
) -> Result<SyncRemoteSummary, AppErrorPayload> {
    let remote_id = input
        .remote_id
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let sealed = state.seal_remote_config(&input.config)?;
    let rec = SyncRemoteRecord {
        remote_id: remote_id.clone(),
        name: input.name.clone(),
        driver: input.driver.clone(),
        config_encrypted: sealed,
        e2e_enabled: input.e2e_enabled,
        enabled: input.enabled,
    };
    state.vault.upsert_sync_remote(&rec)?;
    state.active_remotes.lock().unwrap().remove(&remote_id);
    state.published_catalog_hashes.lock().unwrap().remove(&remote_id);

    Ok(SyncRemoteSummary {
        remote_id,
        name: input.name,
        driver: input.driver,
        e2e_enabled: input.e2e_enabled,
        e2e_unlocked: !input.e2e_enabled,
        enabled: input.enabled,
    })
}


#[tauri::command]
pub fn sync_delete_remote(
    state: State<'_, DesktopAppState>,
    remote_id: String,
) -> Result<(), AppErrorPayload> {
    state.vault.delete_sync_remote(&remote_id)?;
    state.active_remotes.lock().unwrap().remove(&remote_id);
    state.published_catalog_hashes.lock().unwrap().remove(&remote_id);
    Ok(())
}

#[tauri::command]
pub async fn sync_test_remote(
    state: State<'_, DesktopAppState>,
    remote_id: String,
) -> Result<RemoteHealthView, AppErrorPayload> {
    let rec = state
        .vault
        .list_sync_remotes()?
        .into_iter()
        .find(|r| r.remote_id == remote_id)
        .ok_or_else(|| AppErrorPayload::validation(format!("远端 `{remote_id}` 不存在")))?;
    let storage = state.build_storage_from_record(&rec)?;
    let entries = storage.list("").await?;
    let repo_path = "gamesaver-v2/repo.json";
    if storage.head(repo_path).await?.is_some() {
        let raw = storage.read(repo_path).await?;
        let meta: RepoMetadata = serde_json::from_slice(&raw)
            .map_err(|e| AppErrorPayload::internal(format!("远端 repo.json 解析失败：{e}")))?;
        let mismatch = meta.e2e_enabled != rec.e2e_enabled;
        let msg = if mismatch {
            if meta.e2e_enabled {
                "连接正常，但云端目录已有加密仓库标记 (repo.json)，与当前明文模式冲突；可点击「重置云端标记」切换为明文"
            } else {
                "连接正常，但云端目录已有明文仓库标记 (repo.json)，与当前加密模式冲突"
            }
        } else if meta.e2e_enabled {
            "连接正常，云端 E2E 加密仓库已就绪"
        } else {
            "连接正常，云端明文仓库已就绪"
        };
        return Ok(RemoteHealthView {
            reachable: true,
            repo_initialized: true,
            repo_e2e_enabled: Some(meta.e2e_enabled),
            mode_mismatch: mismatch,
            entry_count: entries.len(),
            message: msg.to_string(),
        });
    }
    Ok(RemoteHealthView {
        reachable: true,
        repo_initialized: false,
        repo_e2e_enabled: None,
        mode_mismatch: false,
        entry_count: entries.len(),
        message: "连接正常，远端目录尚未初始化仓库（首次同步时将自动创建）".to_string(),
    })
}

#[tauri::command]
pub async fn sync_reset_remote_repo(
    state: State<'_, DesktopAppState>,
    remote_id: String,
) -> Result<(), AppErrorPayload> {
    let rec = state
        .vault
        .list_sync_remotes()?
        .into_iter()
        .find(|r| r.remote_id == remote_id)
        .ok_or_else(|| AppErrorPayload::validation(format!("远端 `{remote_id}` 不存在")))?;
    let storage = state.build_storage_from_record(&rec)?;
    storage.delete("gamesaver-v2/repo.json").await?;
    state.active_remotes.lock().unwrap().remove(&remote_id);
    state.published_catalog_hashes.lock().unwrap().remove(&remote_id);
    Ok(())
}


#[tauri::command]
pub async fn sync_unlock_e2e(
    state: State<'_, DesktopAppState>,
    remote_id: String,
    passphrase: String,
) -> Result<UnlockE2eResult, AppErrorPayload> {
    let rec = state
        .vault
        .list_sync_remotes()?
        .into_iter()
        .find(|r| r.remote_id == remote_id)
        .ok_or_else(|| AppErrorPayload::validation(format!("远端 `{remote_id}` 不存在")))?;
    let storage = state.build_storage_from_record(&rec)?;
    let handle = init_or_open_remote_repo(
        storage.as_ref(),
        if rec.e2e_enabled {
            Some(passphrase.as_str())
        } else {
            None
        },
        KdfParams::production_default(),
    )
    .await?;

    let recovery_key = handle.recovery_key.map(|rk| rk.to_grouped_string());
    state.active_remotes.lock().unwrap().insert(
        remote_id,
        ActiveRemoteClient {
            storage,
            codec: handle.codec,
            e2e_unlocked: true,
            repo_verified: true,
        },
    );
    Ok(UnlockE2eResult {
        unlocked: true,
        recovery_key,
    })
}

#[tauri::command]
pub async fn sync_inspect_game(
    state: State<'_, DesktopAppState>,
    remote_id: String,
    game_id: String,
    branch: String,
) -> Result<SyncStatusReport, AppErrorPayload> {
    let (storage, codec) = state.ensure_plain_remote_verified(&remote_id).await?;
    let coord = SyncCoordinator::new(
        remote_id.clone(),
        state.vault.clone(),
        storage.clone(),
        codec,
        state.device_identity(),
    );
    let report = coord.inspect_sync_status(&game_id, &branch).await?;
    if matches!(report.relation, DagRelation::UpToDate) {
        if let Some(tip) = report.local_tip.as_deref() {
            let needs_heal = state
                .vault
                .list_sync_refs_for_game(&game_id, &branch)
                .ok()
                .and_then(|list| list.into_iter().find(|r| r.remote_id == remote_id))
                .map(|r| r.remote_tip_id.as_deref() != Some(tip))
                .unwrap_or(true);
            if needs_heal {
                let driver_name = storage.driver_name().to_string();
                let e2e_enabled = state
                    .vault
                    .list_sync_remotes()
                    .ok()
                    .and_then(|list| list.into_iter().find(|r| r.remote_id == remote_id))
                    .map(|r| r.e2e_enabled)
                    .unwrap_or(false);
                let _ = state.vault.upsert_sync_ref(
                    &remote_id,
                    &driver_name,
                    e2e_enabled,
                    &game_id,
                    &branch,
                    Some(tip),
                );
            }
        }
    }
    Ok(report)
}

#[allow(clippy::too_many_arguments)]
fn emit_save_sync_progress(
    app: &AppHandle,
    transfer_id: &str,
    game_id: &str,
    game_name: &str,
    direction: &str,
    stage: &str,
    percent: u8,
    status: &str,
) {
    emit_event(
        app,
        EVENT_SYNC_TRANSFER_PROGRESS,
        serde_json::json!({
            "transferId": transfer_id,
            "gameId": game_id,
            "gameName": game_name,
            "direction": direction,
            "kind": "save_sync",
            "stage": stage,
            "doneBytes": 0,
            "totalBytes": 0,
            "percent": percent,
            "status": status,
        }),
    );
}

/// 核心单游戏云同步执行器（供手动同步按钮与「关闭游戏自动云同步」共同复用）
pub async fn run_game_sync_inner(
    app: Option<&AppHandle>,
    state: &DesktopAppState,
    remote_id: &str,
    game_id: &str,
    branch: &str,
    auto_triggered: bool,
) -> Result<SyncExecutionReport, AppErrorPayload> {
    let _game_lock = state.lock_game_op_async(game_id).await;
    let transfer_id = uuid::Uuid::new_v4().to_string();
    let game_name = state
        .vault
        .get_game(game_id)
        .map(|g| g.display_name)
        .unwrap_or_else(|_| game_id.to_string());
    let start_stage = if auto_triggered {
        "游戏已退出，正在连接云端并校验仓库..."
    } else {
        "正在连接云端并校验仓库..."
    };
    let fail_prefix = if auto_triggered {
        "退出自动云同步失败"
    } else {
        "存档同步失败"
    };
    if let Some(a) = app {
        emit_save_sync_progress(a, &transfer_id, game_id, &game_name, "push", start_stage, 10, "running");
    }

    let (storage, codec) = match state.ensure_plain_remote_verified(remote_id).await {
        Ok(pair) => pair,
        Err(err) => {
            if let Some(a) = app {
                let stage = format!("{fail_prefix}：{}", err.message);
                emit_save_sync_progress(a, &transfer_id, game_id, &game_name, "push", &stage, 0, "error");
            }
            return Err(err);
        }
    };
    let driver_name = storage.driver_name().to_string();
    let e2e_enabled = state
        .vault
        .list_sync_remotes()?
        .into_iter()
        .find(|r| r.remote_id == remote_id)
        .map(|r| r.e2e_enabled)
        .unwrap_or(false);
    let coord = SyncCoordinator::new(
        remote_id.to_string(),
        state.vault.clone(),
        storage.clone(),
        codec.clone(),
        state.device_identity(),
    );
    let stage_cb: Option<SyncStageProgressFn> = app.map(|a| {
        let app_clone = a.clone();
        let tx_id = transfer_id.clone();
        let gid = game_id.to_string();
        let gname = game_name.clone();
        let cb: SyncStageProgressFn = Arc::new(move |pct: u8, stage: &str| {
            emit_save_sync_progress(&app_clone, &tx_id, &gid, &gname, "push", stage, pct, "running");
        });
        cb
    });
    let report = match coord
        .sync_game_auto_with_progress(game_id, branch, stage_cb)
        .await
    {
        Ok(r) => r,
        Err(err) => {
            let payload: AppErrorPayload = err.into();
            if let Some(a) = app {
                let stage = format!("{fail_prefix}：{}", payload.message);
                emit_save_sync_progress(a, &transfer_id, game_id, &game_name, "push", &stage, 0, "error");
            }
            return Err(payload);
        }
    };
    let prefix = if auto_triggered { "自动云同步：" } else { "" };
    let (done_dir, done_stage) = match &report.outcome {
        SyncExecutionOutcome::ConflictPreserved { .. } => (
            "pull",
            format!("{prefix}检测到云端分叉冲突，已保留双边分支"),
        ),
        SyncExecutionOutcome::Pushed {
            uploaded_packs,
            uploaded_objects,
            ..
        } => (
            "push",
            format!("{prefix}已推送 {uploaded_objects} 个存档对象（{uploaded_packs} 个增量包）"),
        ),
        SyncExecutionOutcome::PulledFastForward {
            workspace_updated, ..
        } => (
            "pull",
            if *workspace_updated {
                format!("{prefix}已拉取云端最新存档并更新本地工作区")
            } else {
                format!("{prefix}已拉取云端最新快照到本地金库")
            },
        ),
        SyncExecutionOutcome::UpToDate => ("push", format!("{prefix}云端与本地存档已是最新")),
    };
    if let Some(a) = app {
        emit_save_sync_progress(a, &transfer_id, game_id, &game_name, done_dir, &done_stage, 100, "done");
    }
    match &report.outcome {
        SyncExecutionOutcome::ConflictPreserved {
            conflict_branches, ..
        } => {
            if let (Some(a), Some(first)) = (app, conflict_branches.first()) {
                emit_event(
                    a,
                    EVENT_SYNC_CONFLICT_DETECTED,
                    serde_json::json!({
                        "gameId": game_id,
                        "localBranch": branch,
                        "conflictBranch": first,
                    }),
                );
            }
        }
        SyncExecutionOutcome::Pushed { tip_snapshot_id, .. }
        | SyncExecutionOutcome::PulledFastForward { tip_snapshot_id, .. } => {
            // 存档本体已持久化上云：立即发送同步完成事件刷新 UI，目录与封面补传交由后台按指纹变更静默执行
            if let Some(a) = app {
                emit_event(
                    a,
                    EVENT_SYNC_COMPLETED,
                    serde_json::json!({
                        "gameId": game_id,
                        "remoteId": remote_id,
                        "tipSnapshotId": tip_snapshot_id,
                    }),
                );
                let app_bg = a.clone();
                let rid_bg = remote_id.to_string();
                let storage_bg = storage.clone();
                let codec_bg = codec.clone();
                tauri::async_runtime::spawn(async move {
                    let st = app_bg.state::<DesktopAppState>();
                    let _ = publish_catalog_and_covers_if_changed(
                        &st,
                        &rid_bg,
                        storage_bg,
                        codec_bg,
                        true,
                    )
                    .await;
                });
            } else {
                let _ = publish_catalog_and_covers_if_changed(
                    state,
                    remote_id,
                    storage.clone(),
                    codec.clone(),
                    true,
                )
                .await;
            }
        }
        SyncExecutionOutcome::UpToDate => {
            if let Ok(game) = state.vault.get_game(game_id) {
                // 云端分支同步指针必须锚定在分支最新 tip，不能误写成用户手动回退后的 head_snapshot_id
                let synced_tip = state
                    .vault
                    .get_branch_tip(game_id, branch)
                    .ok()
                    .flatten()
                    .or(game.head_snapshot_id);
                let _ = state.vault.upsert_sync_ref(
                    remote_id,
                    &driver_name,
                    e2e_enabled,
                    game_id,
                    branch,
                    synced_tip.as_deref(),
                );
                if let Some(a) = app {
                    emit_event(
                        a,
                        EVENT_SYNC_COMPLETED,
                        serde_json::json!({
                            "gameId": game_id,
                            "remoteId": remote_id,
                            "tipSnapshotId": synced_tip,
                        }),
                    );
                    let app_bg = a.clone();
                    let rid_bg = remote_id.to_string();
                    let storage_bg = storage.clone();
                    let codec_bg = codec.clone();
                    tauri::async_runtime::spawn(async move {
                        let st = app_bg.state::<DesktopAppState>();
                        let _ = publish_catalog_and_covers_if_changed(
                            &st,
                            &rid_bg,
                            storage_bg,
                            codec_bg,
                            false,
                        )
                        .await;
                    });
                } else {
                    let _ = publish_catalog_and_covers_if_changed(
                        state,
                        remote_id,
                        storage.clone(),
                        codec.clone(),
                        false,
                    )
                    .await;
                }
            }
        }
    }
    Ok(report)
}

/// 判断游戏退出后是否存在尚未推送到已启用云端远端的本地快照（兼顾退出快照与局内热备）
pub fn game_needs_exit_cloud_sync(
    state: &DesktopAppState,
    game_id: &str,
    committed_exit_snapshot: bool,
) -> bool {
    if !state.settings.lock().unwrap().auto_sync_on_exit {
        return false;
    }
    let Ok(remotes) = state.vault.list_sync_remotes() else {
        return false;
    };
    let enabled_remotes: Vec<_> = remotes.into_iter().filter(|r| r.enabled).collect();
    if enabled_remotes.is_empty() {
        return false;
    }
    if committed_exit_snapshot {
        return true;
    }
    let Ok(game) = state.vault.get_game(game_id) else {
        return false;
    };
    let Some(head) = game.head_snapshot_id else {
        return false;
    };
    let refs = state
        .vault
        .list_sync_refs_for_game(game_id, &game.active_branch)
        .unwrap_or_default();
    enabled_remotes.iter().any(|r| {
        let matched = refs.iter().find(|sr| sr.remote_id == r.remote_id);
        matched.and_then(|sr| sr.remote_tip_id.as_deref()) != Some(head.as_str())
    })
}

/// 游戏退出后后台自动同步已启用且就绪的云端远端（跳过尚未输入口令解锁的 E2E 远端）
pub async fn auto_sync_game_on_exit_inner(
    app: Option<&AppHandle>,
    state: &DesktopAppState,
    game_id: &str,
    branch: &str,
) -> Vec<(String, Result<SyncExecutionReport, AppErrorPayload>)> {
    if !state.settings.lock().unwrap().auto_sync_on_exit {
        return Vec::new();
    }
    let Ok(remotes) = state.vault.list_sync_remotes() else {
        return Vec::new();
    };
    let mut results = Vec::new();
    for rec in remotes.into_iter().filter(|r| r.enabled) {
        if rec.e2e_enabled {
            let unlocked = state
                .active_remotes
                .lock()
                .unwrap()
                .get(&rec.remote_id)
                .map(|c| c.e2e_unlocked)
                .unwrap_or(false);
            if !unlocked {
                continue;
            }
        }
        let res = run_game_sync_inner(app, state, &rec.remote_id, game_id, branch, true).await;
        results.push((rec.remote_id, res));
    }
    results
}

#[tauri::command]
pub async fn sync_run_game(
    app: AppHandle,
    state: State<'_, DesktopAppState>,
    remote_id: String,
    game_id: String,
    branch: String,
) -> Result<SyncExecutionReport, AppErrorPayload> {
    run_game_sync_inner(Some(&app), &state, &remote_id, &game_id, &branch, false).await
}

/// 应用启动后静默预热已启用的明文远端连接池与 `repo.json` 校验，消除首次退出自动同步的冷建连停顿。
pub fn spawn_remote_connection_warmup(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
        let state = app.state::<DesktopAppState>();
        let Ok(remotes) = state.vault.list_sync_remotes() else {
            return;
        };
        for rec in remotes.into_iter().filter(|r| r.enabled && !r.e2e_enabled) {
            let _ = state.ensure_plain_remote_verified(&rec.remote_id).await;
        }
    });
}

#[tauri::command]
pub fn sync_get_conflict_comparison(
    state: State<'_, DesktopAppState>,
    remote_id: String,
    game_id: String,
    local_branch: String,
    conflict_branch: String,
) -> Result<ConflictComparisonView, AppErrorPayload> {
    let (storage, codec) = state.get_or_open_plain_remote(&remote_id)?;
    let coord = SyncCoordinator::new(
        remote_id,
        state.vault.clone(),
        storage,
        codec,
        state.device_identity(),
    );
    Ok(coord.build_conflict_comparison(&game_id, &local_branch, &conflict_branch)?)
}

#[tauri::command]
pub async fn sync_resolve_conflict(
    app: AppHandle,
    state: State<'_, DesktopAppState>,
    remote_id: String,
    game_id: String,
    local_branch: String,
    conflict_branch: String,
    choice: ConflictResolutionChoice,
) -> Result<ConflictResolutionResult, AppErrorPayload> {
    let _game_lock = state.lock_game_op_async(&game_id).await;
    let (storage, codec) = state.ensure_plain_remote_verified(&remote_id).await?;
    let coord = SyncCoordinator::new(
        remote_id.clone(),
        state.vault.clone(),
        storage,
        codec,
        state.device_identity(),
    );
    let res = coord
        .resolve_conflict(&game_id, &local_branch, &conflict_branch, choice)
        .await?;
    emit_event(
        &app,
        EVENT_SYNC_COMPLETED,
        serde_json::json!({
            "gameId": game_id,
            "remoteId": remote_id,
            "tipSnapshotId": res.merged_snapshot_id,
        }),
    );
    Ok(res)
}
