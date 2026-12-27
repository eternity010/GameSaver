use crate::archive::{
    hash_file_blake3, package_candidates_to_zip_file, scan_package_candidates, slice_file_to_volume,
};
use crate::staging::{check_disk_space, compute_record_staging_bytes, StagingStore};
use crate::types::{
    now_unix, BodyArchiveError, BodyProgressFn, BodyTransferPhase, BodyTransferProgress,
    BodyTransferRecord, BodyTransferStatus, RecordUpdateFn, RemoteBodyManifest, RemoteBodyVolume,
};
use crate::{emit_record, finalize_error_record, map_sync_err, BodyArchiveService, BODIES_PREFIX};
use gamesaver_sync_engine::{
    CancelFlag, FileTransferOptions, MultipartResumeState, TransferProgressFn,
};
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Instant;
use uuid::Uuid;

impl BodyArchiveService {
    /// 带持久化状态机、磁盘流式 ZIP64 Staging、512 MiB 自动分卷与阶段/分卷级断点续传的本体上传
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
            rec.uploaded_volumes.clear();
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
            let pack_cb: Option<BodyProgressFn> = {
                let upd = on_update.clone();
                let live = live_rec.clone();
                Some(Arc::new(move |p: BodyTransferProgress| {
                    let mut guard = live.lock().unwrap();
                    guard.phase = BodyTransferPhase::Packaging;
                    guard.stage = p.stage;
                    guard.done_bytes = p.done_bytes;
                    guard.total_bytes = p.total_bytes;
                    guard.done_files = p.done_files;
                    guard.total_files = p.total_files;
                    guard.percent = p.percent;
                    guard.updated_at = now_unix();
                    if let Some(cb) = &upd {
                        cb(&guard);
                    }
                }) as BodyProgressFn)
            };

            let zip_out = archive_path.clone();
            let pack_cancel = Some(cancel.clone());
            let pack_res = tokio::task::spawn_blocking(move || {
                package_candidates_to_zip_file(scan, &zip_out, pack_cancel, pack_cb)
            })
            .await
            .map_err(|e| BodyArchiveError::Io(std::io::Error::other(e.to_string())))?;
            // 同步实时打包进度回主记录（即使中途报错/取消也准确保留已处理字节数）
            {
                let latest = live_rec.lock().unwrap();
                rec.done_bytes = latest.done_bytes;
                rec.total_bytes = latest.total_bytes;
                rec.done_files = latest.done_files;
                rec.total_files = latest.total_files;
                rec.percent = latest.percent;
            }
            let (file_count, total_raw_bytes, archive_bytes) = pack_res?;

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

        // 2. 上传归档：<= 512 MiB 单文件直传；> 512 MiB 自动按 512 MiB 分卷上传（每卷独立校验与断点续传）
        let volumes = if rec.archive_bytes > self.volume_max_bytes {
            self.upload_in_volumes(
                store,
                rec,
                &payload_dir,
                &archive_path,
                &version_id,
                cancel,
                &on_update,
            )
            .await?
        } else {
            self.upload_single_archive(
                store,
                rec,
                &payload_dir,
                &archive_path,
                &version_id,
                cancel,
                &on_update,
            )
            .await?;
            Vec::new()
        };

        // 3. 写入云端版本清单（原子对外可见）
        rec.phase = BodyTransferPhase::Finalizing;
        rec.percent = 96;
        rec.speed_bytes_per_sec = 0;
        rec.stage = "正在写入云端版本清单...".to_string();
        rec.updated_at = now_unix();
        store.save_record(rec)?;
        emit_record(&on_update, rec);

        let manifest = RemoteBodyManifest {
            format_version: 1,
            game_id: rec.game_id.clone(),
            version_id: version_id.clone(),
            version_label: rec.version_label.clone(),
            display_name: rec.game_name.clone(),
            executable_rel: executable_rel.replace('\\', "/"),
            file_count: rec.total_files,
            total_raw_bytes: rec.total_raw_bytes,
            archive_bytes: rec.archive_bytes,
            archive_blake3: rec.archive_blake3.clone().unwrap_or_default(),
            excluded_patterns: rec.excluded_patterns.clone(),
            volumes,
            created_at: now_unix(),
        };
        let man_remote = format!("{BODIES_PREFIX}/{}/{version_id}.manifest.json", rec.game_id);
        let man_raw = serde_json::to_vec_pretty(&manifest)?;
        let enc_man = self.codec.encode(&man_remote, &man_raw)?;
        self.storage.write(&man_remote, enc_man).await?;
        self.upsert_store_index_manifest(&manifest).await;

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

    #[allow(clippy::too_many_arguments)]
    async fn upload_single_archive(
        &self,
        store: &StagingStore,
        rec: &mut BodyTransferRecord,
        payload_dir: &Path,
        archive_path: &Path,
        version_id: &str,
        cancel: CancelFlag,
        on_update: &Option<RecordUpdateFn>,
    ) -> Result<(), BodyArchiveError> {
        let zip_remote = format!("{BODIES_PREFIX}/{}/{version_id}.zip", rec.game_id);
        let upload_file_path =
            self.prepare_wire_file(store, rec, payload_dir, archive_path, &zip_remote, "upload.wire")?;
        let res = self
            .stream_upload_part(
                store,
                rec,
                &zip_remote,
                &upload_file_path,
                0,
                rec.archive_bytes,
                None,
                cancel,
                on_update,
            )
            .await;
        if res.is_ok() && upload_file_path != archive_path {
            let _ = fs::remove_file(&upload_file_path);
        }
        res
    }

    #[allow(clippy::too_many_arguments)]
    async fn upload_in_volumes(
        &self,
        store: &StagingStore,
        rec: &mut BodyTransferRecord,
        payload_dir: &Path,
        archive_path: &Path,
        version_id: &str,
        cancel: CancelFlag,
        on_update: &Option<RecordUpdateFn>,
    ) -> Result<Vec<RemoteBodyVolume>, BodyArchiveError> {
        let total_archive = rec.archive_bytes;
        let vol_size = self.volume_max_bytes;
        let total_vols = total_archive.div_ceil(vol_size) as usize;

        for idx in 0..total_vols {
            if rec.uploaded_volumes.iter().any(|v| v.index == idx) {
                continue;
            }
            let offset = (idx as u64).saturating_mul(vol_size);
            let expected_len = (total_archive - offset).min(vol_size);
            let vol_local = payload_dir.join(format!("vol_{idx:03}.part"));
            let src_owned = archive_path.to_path_buf();
            let dst_owned = vol_local.clone();
            let slice_cancel = Some(cancel.clone());
            let (vol_bytes, vol_blake3) = tokio::task::spawn_blocking(move || {
                slice_file_to_volume(&src_owned, offset, expected_len, &dst_owned, slice_cancel)
            })
            .await
            .map_err(|e| BodyArchiveError::Io(std::io::Error::other(e.to_string())))??;

            let remote_name = format!("{version_id}.zip.part{idx:03}");
            let vol_remote = format!("{BODIES_PREFIX}/{}/{remote_name}", rec.game_id);
            let wire_name = format!("upload_vol_{idx:03}.wire");
            let upload_file = self.prepare_wire_file(
                store,
                rec,
                payload_dir,
                &vol_local,
                &vol_remote,
                &wire_name,
            )?;

            let completed_base: u64 = rec.uploaded_volumes.iter().map(|v| v.bytes).sum();
            let res = self
                .stream_upload_part(
                    store,
                    rec,
                    &vol_remote,
                    &upload_file,
                    completed_base,
                    total_archive,
                    Some((idx + 1, total_vols)),
                    cancel.clone(),
                    on_update,
                )
                .await;

            let _ = fs::remove_file(&vol_local);
            res?;
            // 仅在当前分卷上传成功后才删除加密 wire 文件；若中断则保留同密文供下次安全续传
            if upload_file != vol_local {
                let _ = fs::remove_file(&upload_file);
            }

            rec.multipart_resume = None;
            rec.uploaded_volumes.push(RemoteBodyVolume {
                index: idx,
                remote_name,
                bytes: vol_bytes,
                blake3: vol_blake3,
            });
            rec.uploaded_volumes.sort_by_key(|v| v.index);
            rec.updated_at = now_unix();
            store.save_record(rec)?;
        }

        Ok(rec.uploaded_volumes.clone())
    }

    fn prepare_wire_file(
        &self,
        store: &StagingStore,
        rec: &mut BodyTransferRecord,
        payload_dir: &Path,
        plain_path: &Path,
        remote_path: &str,
        wire_filename: &str,
    ) -> Result<std::path::PathBuf, BodyArchiveError> {
        if self.codec.is_encrypted() {
            let wire_path = payload_dir.join(wire_filename);
            // 仅当同一分卷的既有加密 wire 文件仍在暂存区且有断点时才复用，防止不同随机 Nonce 的分片拼接损坏密文
            if rec.multipart_resume.is_some() && wire_path.is_file() {
                return Ok(wire_path);
            }
            if rec.multipart_resume.is_some() {
                rec.multipart_resume = None;
                rec.updated_at = now_unix();
                store.save_record(rec)?;
            }
            let plain = fs::read(plain_path)?;
            let enc = self.codec.encode(remote_path, &plain)?;
            fs::write(&wire_path, &enc)?;
            Ok(wire_path)
        } else {
            Ok(plain_path.to_path_buf())
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn stream_upload_part(
        &self,
        store: &StagingStore,
        rec: &mut BodyTransferRecord,
        remote_path: &str,
        local_path: &Path,
        base_bytes: u64,
        overall_total_bytes: u64,
        vol_label: Option<(usize, usize)>,
        cancel: CancelFlag,
        on_update: &Option<RecordUpdateFn>,
    ) -> Result<(), BodyArchiveError> {
        let shared_rec = Arc::new(Mutex::new(rec.clone()));
        let meter = Arc::new(Mutex::new((Instant::now(), base_bytes, 0u64)));
        let upload_progress: Option<TransferProgressFn> = {
            let live = shared_rec.clone();
            let upd = on_update.clone();
            let meter = meter.clone();
            Some(Arc::new(move |done: u64, total: u64| {
                let overall_done = base_bytes
                    .saturating_add(done)
                    .min(overall_total_bytes.max(total));
                let denom = overall_total_bytes.max(total).max(overall_done);
                let ratio = if denom > 0 {
                    (overall_done as f64 / denom as f64).min(1.0)
                } else {
                    1.0
                };
                let stage_pct = (ratio * 100.0).round().clamp(0.0, 100.0) as u8;
                let pct = (45 + (ratio * 50.0) as u8).min(95);
                let speed_bps = {
                    let mut m = meter.lock().unwrap();
                    let now = Instant::now();
                    let elapsed = now.duration_since(m.0).as_secs_f64();
                    if elapsed >= 0.35 && overall_done >= m.1 {
                        let inst = ((overall_done - m.1) as f64 / elapsed) as u64;
                        let smoothed = if m.2 == 0 {
                            inst
                        } else {
                            (m.2.saturating_mul(7).saturating_add(inst.saturating_mul(3))) / 10
                        };
                        *m = (now, overall_done, smoothed);
                        smoothed
                    } else {
                        m.2
                    }
                };
                let mut guard = live.lock().unwrap();
                guard.phase = BodyTransferPhase::Uploading;
                guard.stage = match vol_label {
                    Some((cur, all)) => {
                        format!("正在分卷上传纯净本体（分卷 {cur}/{all} · 上传 {stage_pct}%）")
                    }
                    None => format!("正在分片上传纯净本体（上传 {stage_pct}%）"),
                };
                guard.done_bytes = overall_done;
                guard.total_bytes = denom;
                guard.speed_bytes_per_sec = speed_bps;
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
                remote_path,
                local_path,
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
        upload_res.map_err(map_sync_err)
    }
}
