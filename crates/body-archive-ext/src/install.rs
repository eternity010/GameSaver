use crate::archive::{concat_volumes_to_file, extract_zip_file_to_dir, hash_file_blake3};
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
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Instant;

impl BodyArchiveService {
    /// 带持久化状态机、磁盘流式下载（支持单包与 512 MiB 多分卷续传）、校验跳过与原子目录替换的本体安装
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
            let needed = if manifest.volumes.is_empty() {
                manifest.archive_bytes
            } else {
                manifest.archive_bytes.saturating_mul(2)
            };
            check_disk_space(&payload_dir, needed)?;

            if manifest.volumes.is_empty() {
                self.download_single_archive(
                    store,
                    rec,
                    &manifest,
                    &payload_dir,
                    &archive_path,
                    &version_id,
                    cancel.clone(),
                    &on_update,
                )
                .await?;
            } else {
                self.download_and_assemble_volumes(
                    store,
                    rec,
                    &manifest,
                    &payload_dir,
                    &archive_path,
                    cancel.clone(),
                    &on_update,
                )
                .await?;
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
        let extract_cb: Option<BodyProgressFn> = {
            let upd = on_update.clone();
            let live = live_rec.clone();
            Some(Arc::new(move |p: BodyTransferProgress| {
                let mut guard = live.lock().unwrap();
                guard.phase = BodyTransferPhase::Extracting;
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
        {
            let latest = live_rec.lock().unwrap();
            rec.done_bytes = latest.done_bytes;
            rec.total_bytes = latest.total_bytes;
            rec.done_files = latest.done_files;
            rec.percent = latest.percent;
        }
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

    #[allow(clippy::too_many_arguments)]
    async fn download_single_archive(
        &self,
        store: &StagingStore,
        rec: &mut BodyTransferRecord,
        manifest: &RemoteBodyManifest,
        payload_dir: &Path,
        archive_path: &Path,
        version_id: &str,
        cancel: CancelFlag,
        on_update: &Option<RecordUpdateFn>,
    ) -> Result<(), BodyArchiveError> {
        let zip_remote = format!("{BODIES_PREFIX}/{}/{version_id}.zip", rec.game_id);
        let dl_part = payload_dir.join("download.wire.part");
        self.stream_download_part(
            rec,
            &zip_remote,
            &dl_part,
            0,
            manifest.archive_bytes,
            None,
            cancel.clone(),
            on_update,
        )
        .await?;

        rec.phase = BodyTransferPhase::Verifying;
        rec.percent = 67;
        rec.speed_bytes_per_sec = 0;
        rec.done_bytes = manifest.archive_bytes;
        rec.total_bytes = manifest.archive_bytes;
        rec.stage = "正在流式校验本体包 BLAKE3 完整性...".to_string();
        rec.updated_at = now_unix();
        store.save_record(rec)?;
        emit_record(on_update, rec);

        self.finalize_wire_download(&zip_remote, &dl_part, archive_path)?;
        let verify_path = archive_path.to_path_buf();
        let verify_cancel = Some(cancel);
        let (actual_hash, _) =
            tokio::task::spawn_blocking(move || hash_file_blake3(&verify_path, verify_cancel))
                .await
                .map_err(|e| BodyArchiveError::Io(std::io::Error::other(e.to_string())))??;
        if actual_hash != manifest.archive_blake3 {
            let _ = fs::remove_file(archive_path);
            return Err(BodyArchiveError::IntegrityMismatch {
                expected: manifest.archive_blake3.clone(),
                actual: actual_hash,
            });
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn download_and_assemble_volumes(
        &self,
        store: &StagingStore,
        rec: &mut BodyTransferRecord,
        manifest: &RemoteBodyManifest,
        payload_dir: &Path,
        archive_path: &Path,
        cancel: CancelFlag,
        on_update: &Option<RecordUpdateFn>,
    ) -> Result<(), BodyArchiveError> {
        let total_vols = manifest.volumes.len();
        let mut part_paths: Vec<PathBuf> = Vec::with_capacity(total_vols);
        let mut completed_bytes: u64 = 0;

        for vol in &manifest.volumes {
            let vol_path = payload_dir.join(format!("dl_vol_{:03}.part", vol.index));
            // 分卷级断点续传：本地已有且 BLAKE3 匹配的分卷直接跳过
            let already_ok = if vol_path.is_file() {
                let p = vol_path.clone();
                let c = Some(cancel.clone());
                matches!(
                    tokio::task::spawn_blocking(move || hash_file_blake3(&p, c))
                        .await
                        .map_err(|e| BodyArchiveError::Io(std::io::Error::other(e.to_string())))?,
                    Ok((h, _)) if h == vol.blake3
                )
            } else {
                false
            };

            if !already_ok {
                let vol_remote = format!("{BODIES_PREFIX}/{}/{}", rec.game_id, vol.remote_name);
                let vol_tmp = payload_dir.join(format!("dl_vol_{:03}.wire.tmp", vol.index));
                self.stream_download_part(
                    rec,
                    &vol_remote,
                    &vol_tmp,
                    completed_bytes,
                    manifest.archive_bytes,
                    Some((vol.index + 1, total_vols)),
                    cancel.clone(),
                    on_update,
                )
                .await?;
                self.finalize_wire_download(&vol_remote, &vol_tmp, &vol_path)?;

                let vp = vol_path.clone();
                let vc = Some(cancel.clone());
                let (actual, _) =
                    tokio::task::spawn_blocking(move || hash_file_blake3(&vp, vc))
                        .await
                        .map_err(|e| BodyArchiveError::Io(std::io::Error::other(e.to_string())))??;
                if actual != vol.blake3 {
                    let _ = fs::remove_file(&vol_path);
                    return Err(BodyArchiveError::IntegrityMismatch {
                        expected: vol.blake3.clone(),
                        actual,
                    });
                }
            }
            completed_bytes = completed_bytes.saturating_add(vol.bytes);
            part_paths.push(vol_path);
        }

        rec.phase = BodyTransferPhase::Verifying;
        rec.percent = 67;
        rec.speed_bytes_per_sec = 0;
        rec.done_bytes = manifest.archive_bytes;
        rec.total_bytes = manifest.archive_bytes;
        rec.stage = format!("正在合并 {total_vols} 个分卷并校验整包 BLAKE3...");
        rec.updated_at = now_unix();
        store.save_record(rec)?;
        emit_record(on_update, rec);

        let parts_owned = part_paths.clone();
        let out_zip = archive_path.to_path_buf();
        let cat_cancel = Some(cancel);
        let (_, actual_hash) = tokio::task::spawn_blocking(move || {
            concat_volumes_to_file(&parts_owned, &out_zip, cat_cancel)
        })
        .await
        .map_err(|e| BodyArchiveError::Io(std::io::Error::other(e.to_string())))??;

        for p in &part_paths {
            let _ = fs::remove_file(p);
        }
        if actual_hash != manifest.archive_blake3 {
            let _ = fs::remove_file(archive_path);
            return Err(BodyArchiveError::IntegrityMismatch {
                expected: manifest.archive_blake3.clone(),
                actual: actual_hash,
            });
        }
        Ok(())
    }

    fn finalize_wire_download(
        &self,
        remote_path: &str,
        wire_path: &Path,
        plain_out: &Path,
    ) -> Result<(), BodyArchiveError> {
        if self.codec.is_encrypted() {
            let wire = fs::read(wire_path)?;
            let plain = self.codec.decode(remote_path, &wire)?;
            fs::write(plain_out, &plain)?;
            let _ = fs::remove_file(wire_path);
        } else {
            if plain_out.exists() {
                let _ = fs::remove_file(plain_out);
            }
            fs::rename(wire_path, plain_out)?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn stream_download_part(
        &self,
        rec: &mut BodyTransferRecord,
        remote_path: &str,
        dst_path: &Path,
        base_bytes: u64,
        overall_total_bytes: u64,
        vol_label: Option<(usize, usize)>,
        cancel: CancelFlag,
        on_update: &Option<RecordUpdateFn>,
    ) -> Result<(), BodyArchiveError> {
        let shared_rec = Arc::new(Mutex::new(rec.clone()));
        let meter = Arc::new(Mutex::new((Instant::now(), base_bytes, 0u64)));
        let dl_cb: Option<TransferProgressFn> = {
            let live = shared_rec.clone();
            let upd = on_update.clone();
            let meter = meter.clone();
            Some(Arc::new(move |done: u64, total: u64| {
                let overall_done = base_bytes.saturating_add(done);
                let denom = overall_total_bytes.max(total).max(overall_done);
                let ratio = if denom > 0 {
                    (overall_done as f64 / denom as f64).min(1.0)
                } else {
                    1.0
                };
                let stage_pct = (ratio * 100.0).round().clamp(0.0, 100.0) as u8;
                let pct = (5 + (ratio * 60.0) as u8).min(65);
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
                guard.phase = BodyTransferPhase::Downloading;
                guard.stage = match vol_label {
                    Some((cur, all)) => format!("正在流式下载分卷 {cur}/{all}（下载 {stage_pct}%）"),
                    None => format!("正在流式下载云端本体（下载 {stage_pct}%）"),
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
        let dl_res = self
            .storage
            .read_to_file(
                remote_path,
                dst_path,
                FileTransferOptions {
                    on_progress: dl_cb,
                    cancel: Some(cancel),
                    resume: None,
                    on_checkpoint: None,
                },
            )
            .await;
        if let Err(e) = dl_res {
            let _ = fs::remove_file(dst_path);
            return Err(map_sync_err(e));
        }
        Ok(())
    }
}
