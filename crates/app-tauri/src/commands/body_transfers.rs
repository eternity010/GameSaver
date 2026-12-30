use crate::commands::body_ext::StoreBodyInstallResult;
use crate::commands::catalog_sync::{sync_local_custom_covers_up, try_pull_remote_cover};
use crate::commands::library::is_local_body_present;
use crate::commands::managed_library::{require_managed_library_root, safe_managed_folder_name};
use crate::error::AppErrorPayload;
use crate::events::{emit_event, EVENT_SYNC_TRANSFER_PROGRESS, EVENT_VAULT_WORKSPACE_CHANGED};
use crate::state::DesktopAppState;
use gamesaver_body_archive_ext::{
    BodyArchiveError, BodyArchiveService, BodyTransferDirection, BodyTransferPhase,
    BodyTransferRecord, BodyTransferStatus, RecordUpdateFn, RemoteBodyManifest,
};
use gamesaver_rule_engine::{PlatformSource, SaveRuleDocument};
use gamesaver_save_vault::{
    CommitSnapshotRequest, InstalledBodyMeta, RegisterGameRequest, SnapshotKind,
};
use gamesaver_sync_engine::{SyncCoordinator, VaultBodyExclusionProvider};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, State};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BodyTransferRecordView {
    pub transfer_id: String,
    pub game_id: String,
    pub game_name: String,
    pub remote_id: String,
    pub kind: String,
    pub direction: String,
    pub status: String,
    pub phase: String,
    pub stage: String,
    pub percent: u8,
    pub done_bytes: u64,
    pub total_bytes: u64,
    pub speed_bytes_per_sec: u64,
    pub done_files: usize,
    pub total_files: usize,
    pub version_id: Option<String>,
    pub archive_ready: bool,
    pub staging_bytes: u64,
    pub uploaded_parts: usize,
    pub total_parts: usize,
    pub error_message: Option<String>,
    pub can_cancel: bool,
    pub can_retry: bool,
    pub can_discard: bool,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscardTransferResult {
    pub transfer_id: String,
    pub reclaimed_bytes: u64,
}

struct TransferLease<'a> {
    state: &'a DesktopAppState,
    game_id: String,
    transfer_id: String,
}

impl Drop for TransferLease<'_> {
    fn drop(&mut self) {
        self.state
            .body_transfers
            .release(&self.game_id, &self.transfer_id);
    }
}

pub fn record_to_view(rec: &BodyTransferRecord, actively_running: bool) -> BodyTransferRecordView {
    let (kind, direction) = match rec.direction {
        BodyTransferDirection::Upload => ("body_upload".to_string(), "push".to_string()),
        BodyTransferDirection::Install => ("body_install".to_string(), "pull".to_string()),
    };
    let status = match rec.status {
        BodyTransferStatus::Queued | BodyTransferStatus::Running => "running",
        BodyTransferStatus::Completed => "done",
        BodyTransferStatus::Failed => "error",
        BodyTransferStatus::Cancelled => "cancelled",
        BodyTransferStatus::Interrupted => "interrupted",
    }
    .to_string();
    let (uploaded_parts, total_parts) = rec
        .multipart_resume
        .as_ref()
        .map(|mp| (mp.uploaded_parts.len(), mp.total_parts))
        .unwrap_or((0, 0));
    let retryable = matches!(
        rec.status,
        BodyTransferStatus::Failed
            | BodyTransferStatus::Cancelled
            | BodyTransferStatus::Interrupted
    );
    BodyTransferRecordView {
        transfer_id: rec.transfer_id.clone(),
        game_id: rec.game_id.clone(),
        game_name: rec.game_name.clone(),
        remote_id: rec.remote_id.clone(),
        kind,
        direction,
        status,
        phase: rec.phase.as_str().to_string(),
        stage: rec.stage.clone(),
        percent: rec.percent,
        done_bytes: rec.done_bytes,
        total_bytes: rec.total_bytes,
        speed_bytes_per_sec: if actively_running {
            rec.speed_bytes_per_sec
        } else {
            0
        },
        done_files: rec.done_files,
        total_files: rec.total_files,
        version_id: rec.version_id.clone(),
        archive_ready: rec.archive_ready,
        staging_bytes: rec.staging_bytes,
        uploaded_parts,
        total_parts,
        error_message: rec.error_message.clone(),
        can_cancel: actively_running,
        can_retry: !actively_running && retryable,
        can_discard: !actively_running,
        created_at: rec.created_at,
        updated_at: rec.updated_at,
    }
}

pub fn emit_transfer_record(app: &AppHandle, rec: &BodyTransferRecord, actively_running: bool) {
    let view = record_to_view(rec, actively_running);
    emit_event(
        app,
        EVENT_SYNC_TRANSFER_PROGRESS,
        serde_json::json!({
            "transferId": view.transfer_id,
            "gameId": view.game_id,
            "gameName": view.game_name,
            "remoteId": view.remote_id,
            "direction": view.direction,
            "kind": view.kind,
            "phase": view.phase,
            "stage": view.stage,
            "doneBytes": view.done_bytes,
            "totalBytes": view.total_bytes,
            "speedBytesPerSec": view.speed_bytes_per_sec,
            "doneFiles": view.done_files,
            "totalFiles": view.total_files,
            "percent": view.percent,
            "status": view.status,
            "versionId": view.version_id,
            "archiveReady": view.archive_ready,
            "stagingBytes": view.staging_bytes,
            "uploadedParts": view.uploaded_parts,
            "totalParts": view.total_parts,
            "errorMessage": view.error_message,
            "canCancel": view.can_cancel,
            "canRetry": view.can_retry,
            "canDiscard": view.can_discard,
        }),
    );
}

fn build_throttled_updater(app: Option<AppHandle>) -> Option<RecordUpdateFn> {
    let app = app?;
    let gate = Arc::new(Mutex::new((
        Instant::now() - Duration::from_secs(1),
        String::new(),
        255u8,
        String::new(),
    )));
    Some(Arc::new(move |rec: &BodyTransferRecord| {
        let phase_str = rec.phase.as_str().to_string();
        let status_str = format!("{:?}", rec.status);
        let terminal = !matches!(
            rec.status,
            BodyTransferStatus::Queued | BodyTransferStatus::Running
        );
        let should_emit = {
            let mut st = gate.lock().unwrap();
            let now = Instant::now();
            if terminal
                || st.1 != phase_str
                || st.2 != rec.percent
                || st.3 != status_str
                || now.duration_since(st.0) >= Duration::from_millis(120)
            {
                *st = (now, phase_str, rec.percent, status_str);
                true
            } else {
                false
            }
        };
        if should_emit {
            emit_transfer_record(&app, rec, !terminal);
        }
    }))
}

pub fn now_unix_sec() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub async fn execute_staged_upload_record(
    app: Option<&AppHandle>,
    state: &DesktopAppState,
    rec: &mut BodyTransferRecord,
) -> Result<RemoteBodyManifest, AppErrorPayload> {
    let cancel = state
        .body_transfers
        .acquire(&rec.game_id, &rec.transfer_id)?;
    let _lease = TransferLease {
        state,
        game_id: rec.game_id.clone(),
        transfer_id: rec.transfer_id.clone(),
    };

    if let Some(a) = app {
        emit_transfer_record(a, rec, true);
    }

    let res = execute_staged_upload_inner(app, state, rec, cancel).await;
    if let Err(ref err) = res {
        if !matches!(
            rec.status,
            BodyTransferStatus::Cancelled | BodyTransferStatus::Failed
        ) {
            mark_record_failed(app, state, rec, &err.message);
        }
    }
    res
}

async fn execute_staged_upload_inner(
    app: Option<&AppHandle>,
    state: &DesktopAppState,
    rec: &mut BodyTransferRecord,
    cancel: gamesaver_sync_engine::CancelFlag,
) -> Result<RemoteBodyManifest, AppErrorPayload> {
    let (storage, codec) = state.ensure_plain_remote_verified(&rec.remote_id).await?;
    let svc = BodyArchiveService::new(
        storage.clone(),
        codec.clone(),
        Arc::new(VaultBodyExclusionProvider::new(state.vault.clone())),
    );
    let staging_base = state.preferred_body_staging_base();
    let updater = build_throttled_updater(app.cloned());
    let manifest = svc
        .run_staged_upload(
            &state.body_transfers.staging,
            rec,
            staging_base.as_deref(),
            cancel,
            updater,
        )
        .await?;

    // 上传纯净本体后同步发布跨机目录与自定义封面
    rec.phase = BodyTransferPhase::Finalizing;
    rec.percent = 99;
    rec.stage = "正在同步跨机目录与游戏封面...".to_string();
    rec.updated_at = now_unix_sec();
    let _ = state.body_transfers.staging.save_record(rec);
    if let Some(a) = app {
        emit_transfer_record(a, rec, true);
    }

    let coord = SyncCoordinator::new(
        rec.remote_id.clone(),
        state.vault.clone(),
        storage.clone(),
        codec,
        state.device_identity(),
    );
    let _ = coord.publish_device_catalog().await;
    sync_local_custom_covers_up(state, storage.as_ref()).await;
    let _ = state.vault.set_installed_body_meta(
        &rec.game_id,
        Some(&InstalledBodyMeta {
            version_id: manifest.version_id.clone(),
            version_label: manifest.version_label.clone(),
            synced_at: manifest.created_at,
        }),
    );

    rec.status = BodyTransferStatus::Completed;
    rec.phase = BodyTransferPhase::Done;
    rec.percent = 100;
    rec.done_bytes = manifest.archive_bytes;
    rec.total_bytes = manifest.archive_bytes;
    rec.done_files = manifest.file_count;
    rec.total_files = manifest.file_count;
    rec.staging_bytes = 0;
    rec.stage = format!("纯净本体上传完成（{} 个文件）", manifest.file_count);
    rec.updated_at = now_unix_sec();
    let _ = state.body_transfers.staging.save_record(rec);
    if let Some(a) = app {
        emit_transfer_record(a, rec, false);
    }
    Ok(manifest)
}

pub async fn execute_staged_install_record(
    app: Option<&AppHandle>,
    state: &DesktopAppState,
    rec: &mut BodyTransferRecord,
) -> Result<StoreBodyInstallResult, AppErrorPayload> {
    let cancel = state
        .body_transfers
        .acquire(&rec.game_id, &rec.transfer_id)?;
    let _lease = TransferLease {
        state,
        game_id: rec.game_id.clone(),
        transfer_id: rec.transfer_id.clone(),
    };

    if let Some(a) = app {
        emit_transfer_record(a, rec, true);
    }

    let _game_lock = state.lock_game_op_async(&rec.game_id).await;
    let res = execute_staged_install_inner(app, state, rec, cancel).await;
    if let Err(ref err) = res {
        if !matches!(
            rec.status,
            BodyTransferStatus::Cancelled | BodyTransferStatus::Failed
        ) {
            mark_record_failed(app, state, rec, &err.message);
        }
    }
    res
}

async fn execute_staged_install_inner(
    app: Option<&AppHandle>,
    state: &DesktopAppState,
    rec: &mut BodyTransferRecord,
    cancel: gamesaver_sync_engine::CancelFlag,
) -> Result<StoreBodyInstallResult, AppErrorPayload> {
    let existing_game = state.vault.get_game(&rec.game_id).ok();
    if rec.target_dir.is_none() {
        let resolved = resolve_install_target(state, &rec.game_id, existing_game.as_ref())?;
        rec.target_dir = Some(resolved);
    }

    // 替换安装前仅当本地本体确实存在时才自动保护工作区未提交存档（已卸载的空目录绝不可误打 0 文件快照覆盖历史 HEAD！）
    let mut safety_snapshot_id = None;
    if existing_game.as_ref().is_some_and(is_local_body_present)
        && state.vault.get_active_rule(&rec.game_id).is_ok()
    {
        let diff = state.vault.inspect_workspace_diff(&rec.game_id)?;
        if diff.has_changes {
            let device_id = state.device_identity().device_id;
            if let Some(snap) = state.vault.commit_snapshot(CommitSnapshotRequest {
                game_id: rec.game_id.clone(),
                kind: SnapshotKind::PreRestore,
                device_id,
                note: Some("云端本体替换安装前自动保护存档".to_string()),
                skip_if_unchanged: true,
                pinned: false,
            })? {
                safety_snapshot_id = Some(snap.snapshot_id);
            }
        }
    }

    let (storage, codec) = state.ensure_plain_remote_verified(&rec.remote_id).await?;
    let svc = BodyArchiveService::new(
        storage.clone(),
        codec.clone(),
        Arc::new(VaultBodyExclusionProvider::new(state.vault.clone())),
    );
    let staging_base = state.preferred_body_staging_base();
    let updater = build_throttled_updater(app.cloned());
    let (manifest, install) = svc
        .run_staged_install(
            &state.body_transfers.staging,
            rec,
            staging_base.as_deref(),
            cancel,
            updater,
        )
        .await?;

    rec.phase = BodyTransferPhase::Finalizing;
    rec.percent = 98;
    rec.stage = "正在纳管游戏库、导入存档规则并恢复最新存档...".to_string();
    rec.updated_at = now_unix_sec();
    let _ = state.body_transfers.staging.save_record(rec);
    if let Some(a) = app {
        emit_transfer_record(a, rec, true);
    }

    let mut registered_in_library = false;
    if existing_game.is_none() {
        state.vault.register_game(RegisterGameRequest {
            game_id: rec.game_id.clone(),
            display_name: manifest.display_name.clone(),
            install_root: install.install_dir.clone(),
            executable_rel: PathBuf::from(&install.executable_rel),
            platform_source: PlatformSource::ManagedBody,
            platform_app_id: None,
        })?;
        registered_in_library = true;
    } else {
        let exe_rel = PathBuf::from(&install.executable_rel);
        let _ = state.vault.update_game_managed_install(
            &rec.game_id,
            &install.install_dir,
            Some(exe_rel.as_path()),
            "managed_body",
        );
    }

    let coord = SyncCoordinator::new(
        rec.remote_id.clone(),
        state.vault.clone(),
        storage.clone(),
        codec,
        state.device_identity(),
    );
    let mut rule_imported = false;
    let mut saves_restored = false;
    // 纯净本体替换覆盖后先将本机最新快照（含替换前安全快照）还原回 <gameRoot>，
    // 确保无论云端处于 UpToDate / Ahead / Behind 都不会丢失目录内存档且工作区保持干净
    if existing_game.is_some() && state.vault.get_active_rule(&rec.game_id).is_ok() {
        let local_restore_id = safety_snapshot_id.clone().or_else(|| {
            state
                .vault
                .get_game(&rec.game_id)
                .ok()
                .and_then(|g| g.head_snapshot_id)
        });
        if let Some(snap_id) = local_restore_id {
            let device_id = state.device_identity().device_id;
            state.vault.restore_snapshot_for_fresh_install(
                &rec.game_id,
                &snap_id,
                &device_id,
            )?;
            saves_restored = true;
        }
    }
    if let Ok(catalog) = coord.list_remote_catalog().await {
        if let Some(rc) = catalog.into_iter().find(|c| c.game_id == rec.game_id) {
            if state.vault.get_active_rule(&rec.game_id).is_err() {
                if let Some(yaml) = &rc.rule_yaml {
                    if let Ok(mut doc) = serde_yaml::from_str::<SaveRuleDocument>(yaml) {
                        doc.game_id = rec.game_id.clone();
                        if state.vault.set_active_rule(&rec.game_id, doc).is_ok() {
                            rule_imported = true;
                        }
                    }
                }
            }
            if state.vault.get_active_rule(&rec.game_id).is_ok() {
                if let Ok(sync_rep) = coord.sync_game_auto(&rec.game_id, &rc.active_branch).await {
                    if matches!(
                        sync_rep.outcome,
                        gamesaver_sync_engine::SyncExecutionOutcome::PulledFastForward {
                            workspace_updated: true,
                            ..
                        }
                    ) {
                        saves_restored = true;
                    }
                }
            }
        }
    }
    try_pull_remote_cover(state, storage.as_ref(), &rec.game_id, &rec.game_id).await;
    let _ = state.vault.set_installed_body_meta(
        &rec.game_id,
        Some(&InstalledBodyMeta {
            version_id: manifest.version_id.clone(),
            version_label: manifest.version_label.clone(),
            synced_at: manifest.created_at,
        }),
    );
    state.sync_daemon_watchlist();

    if let Some(a) = app {
        if let Ok(updated_game) = state.vault.get_game(&rec.game_id) {
            emit_event(
                a,
                EVENT_VAULT_WORKSPACE_CHANGED,
                serde_json::json!({
                    "gameId": updated_game.game_id,
                    "headSnapshotId": updated_game.head_snapshot_id.unwrap_or_default(),
                    "activeBranch": updated_game.active_branch,
                }),
            );
        }
    }

    rec.status = BodyTransferStatus::Completed;
    rec.phase = BodyTransferPhase::Done;
    rec.percent = 100;
    rec.done_files = install.extracted_files;
    rec.total_files = install.extracted_files;
    rec.staging_bytes = 0;
    rec.stage = format!("纯净本体安装完成（{} 个文件）", install.extracted_files);
    rec.updated_at = now_unix_sec();
    let _ = state.body_transfers.staging.save_record(rec);
    if let Some(a) = app {
        emit_transfer_record(a, rec, false);
    }

    Ok(StoreBodyInstallResult {
        install,
        registered_in_library,
        rule_imported,
        saves_restored,
        safety_snapshot_id,
    })
}

fn mark_record_failed(
    app: Option<&AppHandle>,
    state: &DesktopAppState,
    rec: &mut BodyTransferRecord,
    msg: &str,
) {
    rec.status = BodyTransferStatus::Failed;
    rec.error_message = Some(msg.to_string());
    rec.stage = format!("传输失败：{msg}");
    rec.updated_at = now_unix_sec();
    let _ = state.body_transfers.staging.save_record(rec);
    if let Some(a) = app {
        emit_transfer_record(a, rec, false);
    }
}

pub fn resolve_install_target(
    state: &DesktopAppState,
    game_id: &str,
    existing_game: Option<&gamesaver_save_vault::GameRecord>,
) -> Result<PathBuf, AppErrorPayload> {
    if let Some(lg) = existing_game {
        if let Ok(lib_root) = require_managed_library_root(state) {
            if !lg.install_root.as_os_str().is_empty()
                && gamesaver_rule_engine::path_starts_with_ci(&lg.install_root, &lib_root)
            {
                Ok(lg.install_root.clone())
            } else {
                Ok(lib_root.join(safe_managed_folder_name(game_id)))
            }
        } else if !lg.install_root.as_os_str().is_empty() {
            Ok(lg.install_root.clone())
        } else {
            Ok(require_managed_library_root(state)?.join(safe_managed_folder_name(game_id)))
        }
    } else {
        Ok(require_managed_library_root(state)?.join(safe_managed_folder_name(game_id)))
    }
}

pub fn list_transfers_inner(state: &DesktopAppState) -> Vec<BodyTransferRecordView> {
    state
        .body_transfers
        .staging
        .load_all()
        .into_iter()
        .map(|rec| {
            let running = state.body_transfers.is_running(&rec.transfer_id);
            record_to_view(&rec, running)
        })
        .collect()
}

pub fn cancel_transfer_inner(
    app: Option<&AppHandle>,
    state: &DesktopAppState,
    transfer_id: &str,
) -> Result<BodyTransferRecordView, AppErrorPayload> {
    let Some(mut rec) = state.body_transfers.staging.load_record(transfer_id)? else {
        return Err(BodyArchiveError::TransferNotFound(transfer_id.to_string()).into());
    };
    let active = state.body_transfers.request_cancel(transfer_id);
    if active {
        rec.stage = "正在取消任务并保留已完成检查点...".to_string();
        rec.updated_at = now_unix_sec();
        let _ = state.body_transfers.staging.save_record(&rec);
        if let Some(a) = app {
            emit_transfer_record(a, &rec, true);
        }
    } else if matches!(
        rec.status,
        BodyTransferStatus::Queued | BodyTransferStatus::Running
    ) {
        rec.status = BodyTransferStatus::Cancelled;
        rec.stage = "任务已取消".to_string();
        rec.updated_at = now_unix_sec();
        let _ = state.body_transfers.staging.save_record(&rec);
        if let Some(a) = app {
            emit_transfer_record(a, &rec, false);
        }
    }
    Ok(record_to_view(&rec, active))
}

pub async fn retry_transfer_inner(
    app: Option<&AppHandle>,
    state: &DesktopAppState,
    transfer_id: &str,
) -> Result<BodyTransferRecordView, AppErrorPayload> {
    let Some(mut rec) = state.body_transfers.staging.load_record(transfer_id)? else {
        return Err(BodyArchiveError::TransferNotFound(transfer_id.to_string()).into());
    };
    if state.body_transfers.is_running(transfer_id) {
        return Err(BodyArchiveError::TransferAlreadyRunning(rec.game_id).into());
    }
    match rec.direction {
        BodyTransferDirection::Upload => {
            execute_staged_upload_record(app, state, &mut rec).await?;
        }
        BodyTransferDirection::Install => {
            execute_staged_install_record(app, state, &mut rec).await?;
        }
    }
    Ok(record_to_view(&rec, false))
}

pub fn discard_transfer_inner(
    state: &DesktopAppState,
    transfer_id: &str,
) -> Result<DiscardTransferResult, AppErrorPayload> {
    if state.body_transfers.is_running(transfer_id) {
        return Err(AppErrorPayload::validation(
            "该任务仍在运行中，请先点击「取消」再清理暂存包",
        ));
    }
    let reclaimed_bytes = state.body_transfers.staging.discard_record(transfer_id)?;
    Ok(DiscardTransferResult {
        transfer_id: transfer_id.to_string(),
        reclaimed_bytes,
    })
}

#[tauri::command]
pub fn body_ext_list_transfers(state: State<'_, DesktopAppState>) -> Vec<BodyTransferRecordView> {
    list_transfers_inner(&state)
}

#[tauri::command]
pub fn body_ext_cancel_transfer(
    app: AppHandle,
    state: State<'_, DesktopAppState>,
    transfer_id: String,
) -> Result<BodyTransferRecordView, AppErrorPayload> {
    cancel_transfer_inner(Some(&app), &state, &transfer_id)
}

#[tauri::command]
pub async fn body_ext_retry_transfer(
    app: AppHandle,
    state: State<'_, DesktopAppState>,
    transfer_id: String,
) -> Result<BodyTransferRecordView, AppErrorPayload> {
    retry_transfer_inner(Some(&app), &state, &transfer_id).await
}

#[tauri::command]
pub fn body_ext_discard_transfer(
    state: State<'_, DesktopAppState>,
    transfer_id: String,
) -> Result<DiscardTransferResult, AppErrorPayload> {
    discard_transfer_inner(&state, &transfer_id)
}
