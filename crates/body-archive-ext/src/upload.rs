use crate::archive::{
    hash_file_blake3, package_candidates_to_zip_file, scan_package_candidates,
};
use crate::staging::{check_disk_space, compute_record_staging_bytes, StagingStore};
use crate::types::{
    now_unix, BodyArchiveError, BodyProgressFn, BodyTransferPhase, BodyTransferProgress,
    BodyTransferRecord, BodyTransferStatus, RecordUpdateFn, RemoteBodyManifest,
};
use crate::{emit_record, finalize_error_record, map_sync_err, BodyArchiveService, BODIES_PREFIX};
use gamesaver_sync_engine::{
    CancelFlag, FileTransferOptions, MultipartResumeState, TransferProgressFn,
};
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

impl BodyArchiveService {
    /// 带持久化状态机、磁盘流式 Staging 与阶段级断点续传的纯净本体上传
    pub async fn run_staged_upload(
        &self,
        store: &StagingStore,
        rec: &mut BodyTransferRecord,
        preferred_staging_base: Option<&Path>,
        cancel: CancelFlag,
        on_update: Option<RecordUpdateFn>,
    ) -> Result<RemoteBodyManifest, BodyArchiveError> {
        let res = self
            .run_staged_upload_inner(
                store,
                rec,
                preferred_staging_base,
                cancel,
                on_update.clone(),
            )
            .await;
        match res {
            Ok(manifest) => Ok(manifest),
            Err(err) => {
                finalize_error_record(store, rec, &err, &on_update);
                Err(err)
            }
        }
    }

    async fn run_staged_upload_inner(
        &self,
        store: &StagingStore,
        rec: &mut BodyTransferRecord,
        preferred_staging_base: Option<&Path>,
        cancel: CancelFlag,
        on_update: Option<RecordUpdateFn>,
    ) -> Result<RemoteBodyManifest, BodyArchiveError> {
        let install_root = rec
            .source_dir
            .clone()
            .ok_or_else(|| BodyArchiveError::SourceNotFound(rec.game_id.clone()))?;
        if !install_root.is_dir() {
            return Err(BodyArchiveError::SourceNotFound(
                install_root.display().to_string(),
            ));
        }
        let executable_rel = rec.executable_rel.clone().unwrap_or_default();
        let version_id = rec
            .version_id
            .get_or_insert_with(|| Uuid::new_v4().to_string())
            .clone();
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
        rec.updated_at = now_unix();
        store.save_record(rec)?;

        // 1. 阶段级续传检查：若本地暂存 ZIP 已生成且 BLAKE3 完整一致，直接跳过扫描与打包！
        let can_reuse_archive = if rec.archive_ready && archive_path.is_file() {
            if let Some(expected_hash) = rec.archive_blake3.clone() {
                let p = archive_path.clone();
                let c = Some(cancel.clone());
                match tokio::task::spawn_blocking(move || hash_file_blake3(&p, c))
                    .await
                    .map_err(|e| BodyArchiveError::Io(std::io::Error::other(e.to_string())))?
                {
                    Ok((actual, bytes)) if actual == expected_hash => {
                        rec.archive_bytes = bytes;
                        true
                    }
                    Err(BodyArchiveError::Cancelled) => return Err(BodyArchiveError::Cancelled),
                    _ => false,
                }
            } else {
                false
            }
        } else {
            false
        };

        if can_reuse_archive {
            rec.phase = BodyTransferPhase::Uploading;
            rec.percent = 45;
            rec.stage = "检测到完整本地暂存压缩包，已跳过打包直接续传...".to_string();
            rec.staging_bytes = compute_record_staging_bytes(rec);
            rec.updated_at = now_unix();
            store.save_record(rec)?;
            emit_record(&on_update, rec);
        } else {
            rec.archive_ready = false;
            rec.multipart_resume = None;
            rec.phase = BodyTransferPhase::Scanning;
            rec.percent = 2;
            rec.stage = "正在扫描本体目录并排除受保护存档...".to_string();
            rec.updated_at = now_unix();
            store.save_record(rec)?;
            emit_record(&on_update, rec);

            let mut excluded_patterns = self
                .exclusions
                .protected_relative_exclusions(&rec.game_id)?;
            excluded_patterns.extend(
                ["**/*.log", "**/*.tmp", "**/*.dmp", "**/Crashpad/**"]
                    .into_iter()
                    .map(ToString::to_string),
            );
            excluded_patterns.sort();
            excluded_patterns.dedup();
            rec.excluded_patterns = excluded_patterns.clone();

            let scan_root = install_root.clone();
            let scan_excl = excluded_patterns.clone();
            let scan_cancel = Some(cancel.clone());
            let scan = tokio::task::spawn_blocking(move || {
                scan_package_candidates(&scan_root, &scan_excl, &scan_cancel)
            })
            .await
            .map_err(|e| BodyArchiveError::Io(std::io::Error::other(e.to_string())))??;

            let need_space = scan.est_raw_bytes.saturating_add(scan.est_raw_bytes / 20);
            fs::create_dir_all(&payload_dir)?;
            check_disk_space(&payload_dir, need_space)?;

            rec.phase = BodyTransferPhase::Packaging;
            rec.total_files = scan.candidates.len();
            rec.total_bytes = scan.est_raw_bytes;
            rec.percent = 5;
            rec.stage = format!("正在流式打包纯净本体：0/{} 文件", scan.candidates.len());
            rec.updated_at = now_unix();
            store.save_record(rec)?;
            emit_record(&on_update, rec);

            let live_rec = Arc::new(Mutex::new(rec.clone()));
            let pack_cb: Option<BodyProgressFn> = on_update.as_ref().map(|upd| {
                let upd = upd.clone();
                let live = live_rec.clone();
                Arc::new(move |p: BodyTransferProgress| {
                    let mut guard = live.lock().unwrap();
                    guard.phase = BodyTransferPhase::Packaging;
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

            let zip_out = archive_path.clone();
            let pack_cancel = Some(cancel.clone());
            let (file_count, total_raw_bytes, archive_bytes) =
                tokio::task::spawn_blocking(move || {
                    package_candidates_to_zip_file(scan, &zip_out, pack_cancel, pack_cb)
                })
                .await
                .map_err(|e| BodyArchiveError::Io(std::io::Error::other(e.to_string())))??;

            rec.phase = BodyTransferPhase::Hashing;
            rec.percent = 42;
            rec.done_files = file_count;
            rec.total_files = file_count;
            rec.total_raw_bytes = total_raw_bytes;
            rec.archive_bytes = archive_bytes;
            rec.done_bytes = archive_bytes;
            rec.total_bytes = archive_bytes;
            rec.staging_bytes = compute_record_staging_bytes(rec);
            rec.stage = "正在流式计算 BLAKE3 完整性校验...".to_string();
            rec.updated_at = now_unix();
            store.save_record(rec)?;
            emit_record(&on_update, rec);

            let hash_path = archive_path.clone();
            let hash_cancel = Some(cancel.clone());
            let (archive_blake3, _) =
                tokio::task::spawn_blocking(move || hash_file_blake3(&hash_path, hash_cancel))
                    .await
                    .map_err(|e| BodyArchiveError::Io(std::io::Error::other(e.to_string())))??;

            rec.archive_blake3 = Some(archive_blake3);
            rec.archive_ready = true;
            rec.staging_bytes = compute_record_staging_bytes(rec);
            rec.percent = 44;
            rec.updated_at = now_unix();
            store.save_record(rec)?;
            emit_record(&on_update, rec);
        }

        // 2. 准备远端上传文件（明文零拷贝直传 archive.zip；加密模式落盘 archive.wire）
        let zip_remote = format!("{BODIES_PREFIX}/{}/{version_id}.zip", rec.game_id);
        let upload_file_path = if self.codec.is_encrypted() {
            let wire_path = payload_dir.join("archive.wire");
            let plain = fs::read(&archive_path)?;
            let enc = self.codec.encode(&zip_remote, &plain)?;
            fs::write(&wire_path, &enc)?;
            wire_path
        } else {
            archive_path.clone()
        };

        let shared_rec = Arc::new(Mutex::new(rec.clone()));
        let upload_progress: Option<TransferProgressFn> = {
            let live = shared_rec.clone();
            let upd = on_update.clone();
            Some(Arc::new(move |done: u64, total: u64| {
                let ratio = if total > 0 {
                    (done as f64 / total as f64).min(1.0)
                } else {
                    1.0
                };
                let pct = (45 + (ratio * 50.0) as u8).min(95);
                let mut guard = live.lock().unwrap();
                guard.phase = BodyTransferPhase::Uploading;
                guard.stage = format!("正在分片上传纯净本体归档 ({pct}%)");
                guard.done_bytes = done;
                guard.total_bytes = total;
                guard.percent = pct;
                guard.updated_at = now_unix();
                if let Some(cb) = &upd {
                    cb(&guard);
                }
            }) as TransferProgressFn)
        };
        let store_cp = store.clone();
        let live_cp = shared_rec.clone();
        let on_checkpoint = Some(Arc::new(move |mp: &MultipartResumeState| {
            let mut guard = live_cp.lock().unwrap();
            guard.multipart_resume = Some(mp.clone());
            guard.updated_at = now_unix();
            let _ = store_cp.save_record(&guard);
        }) as gamesaver_sync_engine::ResumeCheckpointFn);

        let upload_res = self
            .storage
            .write_file(
                &zip_remote,
                &upload_file_path,
                FileTransferOptions {
                    on_progress: upload_progress,
                    cancel: Some(cancel),
                    resume: rec.multipart_resume.clone(),
                    on_checkpoint,
                },
            )
            .await;
        {
            let latest = shared_rec.lock().unwrap();
            rec.multipart_resume = latest.multipart_resume.clone();
            rec.done_bytes = latest.done_bytes;
            rec.total_bytes = latest.total_bytes;
            rec.percent = latest.percent;
        }
        upload_res.map_err(map_sync_err)?;

        // 3. 写入云端版本清单（原子对外可见）
        rec.phase = BodyTransferPhase::Finalizing;
        rec.percent = 96;
        rec.stage = "正在写入云端版本清单...".to_string();
        rec.updated_at = now_unix();
        store.save_record(rec)?;
        emit_record(&on_update, rec);

        let manifest = RemoteBodyManifest {
            format_version: 1,
            game_id: rec.game_id.clone(),
            version_id: version_id.clone(),
            display_name: rec.game_name.clone(),
            executable_rel: executable_rel.replace('\\', "/"),
            file_count: rec.total_files,
            total_raw_bytes: rec.total_raw_bytes,
            archive_bytes: rec.archive_bytes,
            archive_blake3: rec.archive_blake3.clone().unwrap_or_default(),
            excluded_patterns: rec.excluded_patterns.clone(),
            created_at: now_unix(),
        };
        let man_remote = format!("{BODIES_PREFIX}/{}/{version_id}.manifest.json", rec.game_id);
        let man_raw = serde_json::to_vec_pretty(&manifest)?;
        let enc_man = self.codec.encode(&man_remote, &man_raw)?;
        self.storage.write(&man_remote, enc_man).await?;

        // 4. 自动清理本地暂存压缩包
        rec.phase = BodyTransferPhase::Cleaning;
        rec.percent = 98;
        rec.stage = "正在清理本地暂存压缩包...".to_string();
        rec.updated_at = now_unix();
        store.save_record(rec)?;
        emit_record(&on_update, rec);
        store.cleanup_payload_files(rec);
        store.save_record(rec)?;

        Ok(manifest)
    }
}
