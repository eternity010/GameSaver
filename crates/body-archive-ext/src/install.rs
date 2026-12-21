use crate::archive::{extract_zip_file_to_dir, hash_file_blake3};
use crate::staging::{
    atomic_swap_directory, check_disk_space, compute_record_staging_bytes, sibling_temp_path,
    StagingStore,
};
use crate::types::{
    now_unix, BodyArchiveError, BodyInstallReport, BodyProgressFn, BodyTransferPhase,
    BodyTransferProgress, BodyTransferRecord, BodyTransferStatus, RecordUpdateFn,
    RemoteBodyManifest,
};
use crate::{emit_record, finalize_error_record, map_sync_err, BodyArchiveService, BODIES_PREFIX};
use gamesaver_sync_engine::{CancelFlag, FileTransferOptions, SyncError, TransferProgressFn};
use std::fs;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

impl BodyArchiveService {
    /// 带持久化状态机、磁盘流式下载、校验跳过续传与原子目录替换的云端本体安装
    pub async fn run_staged_install(
        &self,
        store: &StagingStore,
        rec: &mut BodyTransferRecord,
        preferred_staging_base: Option<&Path>,
        cancel: CancelFlag,
        on_update: Option<RecordUpdateFn>,
    ) -> Result<(RemoteBodyManifest, BodyInstallReport), BodyArchiveError> {
        let res = self
            .run_staged_install_inner(
                store,
                rec,
                preferred_staging_base,
                cancel,
                on_update.clone(),
            )
            .await;
        match res {
            Ok(pair) => Ok(pair),
            Err(err) => {
                finalize_error_record(store, rec, &err, &on_update);
                Err(err)
            }
        }
    }

    async fn run_staged_install_inner(
        &self,
        store: &StagingStore,
        rec: &mut BodyTransferRecord,
        preferred_staging_base: Option<&Path>,
        cancel: CancelFlag,
        on_update: Option<RecordUpdateFn>,
    ) -> Result<(RemoteBodyManifest, BodyInstallReport), BodyArchiveError> {
        let version_id = rec
            .version_id
            .clone()
            .ok_or_else(|| BodyArchiveError::RemoteVersionNotFound {
                game_id: rec.game_id.clone(),
                version_id: String::new(),
            })?;
        let target_dir = rec
            .target_dir
            .clone()
            .ok_or_else(|| BodyArchiveError::SourceNotFound("缺少目标安装目录".into()))?;
        let payload_dir = rec
            .payload_dir
            .get_or_insert_with(|| store.payload_dir_for(&rec.transfer_id, preferred_staging_base))
            .clone();
        let archive_path = rec
            .archive_path
            .get_or_insert_with(|| payload_dir.join("archive.zip"))
            .clone();

        rec.status = BodyTransferStatus::Running;
        rec.error_message = None;
        rec.phase = BodyTransferPhase::Downloading;
        rec.percent = 3;
        rec.stage = "正在读取云端本体清单...".to_string();
        rec.updated_at = now_unix();
        store.save_record(rec)?;
        emit_record(&on_update, rec);

        let man_remote = format!("{BODIES_PREFIX}/{}/{version_id}.manifest.json", rec.game_id);
        let man_wire = match self.storage.read(&man_remote).await {
            Ok(b) => b,
            Err(SyncError::NotFound(_)) => {
                return Err(BodyArchiveError::RemoteVersionNotFound {
                    game_id: rec.game_id.clone(),
                    version_id,
                });
            }
            Err(e) => return Err(BodyArchiveError::Sync(e)),
        };
        let man_plain = self.codec.decode(&man_remote, &man_wire)?;
        let manifest: RemoteBodyManifest = serde_json::from_slice(&man_plain)?;

        rec.game_name = manifest.display_name.clone();
        rec.executable_rel = Some(manifest.executable_rel.clone());
        rec.total_files = manifest.file_count;
        rec.archive_bytes = manifest.archive_bytes;
        rec.total_raw_bytes = manifest.total_raw_bytes;
        rec.archive_blake3 = Some(manifest.archive_blake3.clone());
        store.save_record(rec)?;

        // 1. 阶段级续传检查：若本地已完整下载并通过 BLAKE3 校验，直接跳过下载！
        let can_reuse_download = if rec.archive_ready && archive_path.is_file() {
            let p = archive_path.clone();
            let c = Some(cancel.clone());
            match tokio::task::spawn_blocking(move || hash_file_blake3(&p, c))
                .await
                .map_err(|e| BodyArchiveError::Io(std::io::Error::other(e.to_string())))?
            {
                Ok((actual, _)) => actual == manifest.archive_blake3,
                Err(BodyArchiveError::Cancelled) => return Err(BodyArchiveError::Cancelled),
                _ => false,
            }
        } else {
            false
        };

        if can_reuse_download {
            rec.phase = BodyTransferPhase::Verifying;
            rec.percent = 68;
            rec.done_bytes = manifest.archive_bytes;
            rec.total_bytes = manifest.archive_bytes;
            rec.stage = "检测到完整本地暂存归档，已跳过下载直接校验解压...".to_string();
            rec.staging_bytes = compute_record_staging_bytes(rec);
            rec.updated_at = now_unix();
            store.save_record(rec)?;
            emit_record(&on_update, rec);
        } else {
            fs::create_dir_all(&payload_dir)?;
            check_disk_space(&payload_dir, manifest.archive_bytes)?;

            let zip_remote = format!("{BODIES_PREFIX}/{}/{version_id}.zip", rec.game_id);
            let dl_part = payload_dir.join("download.wire.part");
            let shared_rec = Arc::new(Mutex::new(rec.clone()));
            let dl_cb: Option<TransferProgressFn> = {
                let live = shared_rec.clone();
                let upd = on_update.clone();
                let fallback_total = manifest.archive_bytes;
                Some(Arc::new(move |done: u64, total: u64| {
                    let denom = if total > 0 { total } else { fallback_total };
                    let ratio = if denom > 0 {
                        (done as f64 / denom as f64).min(1.0)
                    } else {
                        1.0
                    };
                    let pct = (5 + (ratio * 60.0) as u8).min(65);
                    let mut guard = live.lock().unwrap();
                    guard.phase = BodyTransferPhase::Downloading;
                    guard.stage = format!("正在流式下载云端本体压缩包 ({pct}%)");
                    guard.done_bytes = done;
                    guard.total_bytes = denom.max(done);
                    guard.percent = pct;
                    guard.updated_at = now_unix();
                    if let Some(cb) = &upd {
                        cb(&guard);
                    }
                }) as TransferProgressFn)
            };

            let dl_res = self
                .storage
                .read_to_file(
                    &zip_remote,
                    &dl_part,
                    FileTransferOptions {
                        on_progress: dl_cb,
                        cancel: Some(cancel.clone()),
                        resume: None,
                        on_checkpoint: None,
                    },
                )
                .await;
            if let Err(e) = dl_res {
                let _ = fs::remove_file(&dl_part);
                return Err(map_sync_err(e));
            }

            rec.phase = BodyTransferPhase::Verifying;
            rec.percent = 67;
            rec.done_bytes = manifest.archive_bytes;
            rec.total_bytes = manifest.archive_bytes;
            rec.stage = "正在流式校验本体包 BLAKE3 完整性...".to_string();
            rec.updated_at = now_unix();
            store.save_record(rec)?;
            emit_record(&on_update, rec);

            if self.codec.is_encrypted() {
                let wire = fs::read(&dl_part)?;
                let plain = self.codec.decode(&zip_remote, &wire)?;
                fs::write(&archive_path, &plain)?;
                let _ = fs::remove_file(&dl_part);
            } else {
                if archive_path.exists() {
                    let _ = fs::remove_file(&archive_path);
                }
                fs::rename(&dl_part, &archive_path)?;
            }

            let verify_path = archive_path.clone();
            let verify_cancel = Some(cancel.clone());
            let (actual_hash, _) =
                tokio::task::spawn_blocking(move || hash_file_blake3(&verify_path, verify_cancel))
                    .await
                    .map_err(|e| BodyArchiveError::Io(std::io::Error::other(e.to_string())))??;
            if actual_hash != manifest.archive_blake3 {
                let _ = fs::remove_file(&archive_path);
                return Err(BodyArchiveError::IntegrityMismatch {
                    expected: manifest.archive_blake3,
                    actual: actual_hash,
                });
            }
            rec.archive_ready = true;
            rec.staging_bytes = compute_record_staging_bytes(rec);
            rec.percent = 69;
            rec.updated_at = now_unix();
            store.save_record(rec)?;
            emit_record(&on_update, rec);
        }

        // 2. 预检目标盘空间，解压至同盘临时目录（失败或取消立即清理临时目录，绝不破坏已有本体）
        if let Some(parent) = target_dir.parent() {
            fs::create_dir_all(parent)?;
        }
        check_disk_space(&target_dir, manifest.total_raw_bytes)?;

        let extract_dir = sibling_temp_path(&target_dir, "gs_installing");
        rec.phase = BodyTransferPhase::Extracting;
        rec.percent = 70;
        rec.done_files = 0;
        rec.stage = format!("正在流式解压本体文件：0/{}", manifest.file_count);
        rec.updated_at = now_unix();
        store.save_record(rec)?;
        emit_record(&on_update, rec);

        let live_rec = Arc::new(Mutex::new(rec.clone()));
        let extract_cb: Option<BodyProgressFn> = on_update.as_ref().map(|upd| {
            let upd = upd.clone();
            let live = live_rec.clone();
            Arc::new(move |p: BodyTransferProgress| {
                let mut guard = live.lock().unwrap();
                guard.phase = BodyTransferPhase::Extracting;
                guard.stage = p.stage;
                guard.done_bytes = p.done_bytes;
                guard.total_bytes = p.total_bytes;
                guard.done_files = p.done_files;
                guard.total_files = p.total_files;
                guard.percent = p.percent;
                guard.updated_at = now_unix();
                upd(&guard);
            }) as BodyProgressFn
        });

        let zip_in = archive_path.clone();
        let out_tmp = extract_dir.clone();
        let expected_files = manifest.file_count;
        let total_raw_bytes = manifest.total_raw_bytes;
        let extract_cancel = Some(cancel.clone());
        let extracted_res = tokio::task::spawn_blocking(move || {
            extract_zip_file_to_dir(
                &zip_in,
                &out_tmp,
                expected_files,
                total_raw_bytes,
                extract_cancel,
                extract_cb,
            )
        })
        .await
        .map_err(|e| BodyArchiveError::Io(std::io::Error::other(e.to_string())))?;

        let extracted_files = match extracted_res {
            Ok(n) => n,
            Err(e) => {
                let _ = fs::remove_dir_all(&extract_dir);
                return Err(e);
            }
        };

        // 3. 原子替换目标安装目录（原有目录失败自动回滚）
        if cancel.load(Ordering::Relaxed) {
            let _ = fs::remove_dir_all(&extract_dir);
            return Err(BodyArchiveError::Cancelled);
        }
        rec.phase = BodyTransferPhase::Committing;
        rec.percent = 94;
        rec.done_files = extracted_files;
        rec.stage = "正在原子切换安装目录...".to_string();
        rec.updated_at = now_unix();
        store.save_record(rec)?;
        emit_record(&on_update, rec);

        if let Err(e) = atomic_swap_directory(&extract_dir, &target_dir) {
            let _ = fs::remove_dir_all(&extract_dir);
            return Err(e);
        }

        // 4. 自动清理本地暂存压缩包
        rec.phase = BodyTransferPhase::Cleaning;
        rec.percent = 96;
        rec.stage = "正在清理本地暂存压缩包...".to_string();
        rec.updated_at = now_unix();
        store.save_record(rec)?;
        emit_record(&on_update, rec);
        store.cleanup_payload_files(rec);
        store.save_record(rec)?;

        let report = BodyInstallReport {
            game_id: rec.game_id.clone(),
            version_id,
            install_dir: target_dir,
            extracted_files,
            executable_rel: manifest.executable_rel.clone(),
        };
        Ok((manifest, report))
    }
}
