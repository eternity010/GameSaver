pub mod archive;
mod install;
pub mod staging;
pub mod types;
mod upload;

pub use staging::{atomic_swap_directory, check_disk_space, StagingStore};
pub use types::{
    BodyArchiveError, BodyInstallReport, BodyProgressFn, BodyTransferDirection, BodyTransferPhase,
    BodyTransferProgress, BodyTransferRecord, BodyTransferStatus, RecordUpdateFn,
    RemoteBodyGameGroup, RemoteBodyManifest, RemoteBodyVolume,
};

use gamesaver_sync_engine::{BodyExclusionProvider, PayloadCodec, RemoteStorage, SyncError};
use staging::compute_record_staging_bytes;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use types::now_unix;
use uuid::Uuid;

pub(crate) const BODIES_PREFIX: &str = "gamesaver-v2/bodies";
/// 超过该体积自动按 512 MiB 分卷上传/下载（避开百度网盘 4 GiB/1024 分片与各类代理单文件限制）
pub const DEFAULT_VOLUME_MAX_BYTES: u64 = 512 * 1024 * 1024;

/// 彻底解耦的可选扩展模块（ADR-007）：
/// - 只通过 `BodyExclusionProvider` 单向读取 `<gameRoot>` 内受保护存档排除规则；
/// - 全程磁盘流式 Staging（ZIP64 + 512 MiB 自动分卷 + 恒定低内存）；
/// - 持久化任务状态机支持崩溃恢复、任意阶段取消、阶段/分卷级断点续传与暂存清理。
pub struct BodyArchiveService {
    pub(crate) storage: Arc<dyn RemoteStorage>,
    pub(crate) codec: Arc<dyn PayloadCodec>,
    pub(crate) exclusions: Arc<dyn BodyExclusionProvider>,
    pub(crate) volume_max_bytes: u64,
}

impl BodyArchiveService {
    pub fn new(
        storage: Arc<dyn RemoteStorage>,
        codec: Arc<dyn PayloadCodec>,
        exclusions: Arc<dyn BodyExclusionProvider>,
    ) -> Self {
        Self {
            storage,
            codec,
            exclusions,
            volume_max_bytes: DEFAULT_VOLUME_MAX_BYTES,
        }
    }

    pub fn with_volume_max_bytes(mut self, bytes: u64) -> Self {
        self.volume_max_bytes = bytes.max(1024);
        self
    }

    pub async fn package_and_upload(
        &self,
        game_id: &str,
        display_name: &str,
        install_root: &Path,
        executable_rel: &str,
    ) -> Result<RemoteBodyManifest, BodyArchiveError> {
        self.package_and_upload_with_progress(
            game_id,
            display_name,
            install_root,
            executable_rel,
            None,
        )
        .await
    }

    pub async fn package_and_upload_with_progress(
        &self,
        game_id: &str,
        display_name: &str,
        install_root: &Path,
        executable_rel: &str,
        on_progress: Option<BodyProgressFn>,
    ) -> Result<RemoteBodyManifest, BodyArchiveError> {
        let tmp = tempfile::tempdir()?;
        let store = StagingStore::new(tmp.path().join("index"));
        let now = now_unix();
        let mut rec = BodyTransferRecord {
            transfer_id: Uuid::new_v4().to_string(),
            game_id: game_id.to_string(),
            game_name: display_name.to_string(),
            remote_id: "default".to_string(),
            direction: BodyTransferDirection::Upload,
            status: BodyTransferStatus::Queued,
            phase: BodyTransferPhase::Queued,
            stage: "正在准备打包...".to_string(),
            percent: 0,
            done_bytes: 0,
            total_bytes: 0,
            speed_bytes_per_sec: 0,
            done_files: 0,
            total_files: 0,
            source_dir: Some(install_root.to_path_buf()),
            executable_rel: Some(executable_rel.to_string()),
            target_dir: None,
            version_id: Some(Uuid::new_v4().to_string()),
            payload_dir: None,
            archive_path: None,
            archive_ready: false,
            archive_bytes: 0,
            total_raw_bytes: 0,
            archive_blake3: None,
            excluded_patterns: Vec::new(),
            uploaded_volumes: Vec::new(),
            multipart_resume: None,
            staging_bytes: 0,
            error_message: None,
            created_at: now,
            updated_at: now,
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let updater = on_progress.map(record_to_progress_bridge);
        self.run_staged_upload(&store, &mut rec, None, cancel, updater)
            .await
    }

    pub async fn list_remote_versions(
        &self,
        game_id: &str,
    ) -> Result<Vec<RemoteBodyManifest>, BodyArchiveError> {
        let dir = format!("{BODIES_PREFIX}/{game_id}");
        let entries = match self.storage.list(&dir).await {
            Ok(v) => v,
            Err(SyncError::NotFound(_)) => return Ok(Vec::new()),
            Err(e) => return Err(BodyArchiveError::Sync(e)),
        };
        let mut out = Vec::new();
        for e in entries {
            if e.is_dir || !e.path.ends_with(".manifest.json") {
                continue;
            }
            let wire = self.storage.read(&e.path).await?;
            let plain = self.codec.decode(&e.path, &wire)?;
            let manifest: RemoteBodyManifest = serde_json::from_slice(&plain)?;
            out.push(manifest);
        }
        out.sort_by_key(|b| std::cmp::Reverse(b.created_at));
        Ok(out)
    }

    pub async fn list_all_remote_bodies(&self) -> Result<Vec<RemoteBodyGameGroup>, BodyArchiveError> {
        let entries = match self.storage.list(BODIES_PREFIX).await {
            Ok(v) => v,
            Err(SyncError::NotFound(_)) => return Ok(Vec::new()),
            Err(e) => return Err(BodyArchiveError::Sync(e)),
        };
        let mut game_ids = Vec::new();
        for e in entries {
            let trimmed = e.path.trim_end_matches('/');
            if let Some(rest) = trimmed.strip_prefix(&format!("{BODIES_PREFIX}/")) {
                if let Some(gid) = rest.split('/').next().filter(|s| !s.is_empty()) {
                    if !game_ids.iter().any(|x| x == gid) {
                        game_ids.push(gid.to_string());
                    }
                }
            }
        }
        let mut groups = Vec::new();
        for gid in game_ids {
            let versions = self.list_remote_versions(&gid).await?;
            let Some(latest) = versions.first() else {
                continue;
            };
            groups.push(RemoteBodyGameGroup {
                game_id: latest.game_id.clone(),
                display_name: latest.display_name.clone(),
                executable_rel: latest.executable_rel.clone(),
                latest_version_id: latest.version_id.clone(),
                latest_archive_bytes: latest.archive_bytes,
                latest_total_raw_bytes: latest.total_raw_bytes,
                latest_file_count: latest.file_count,
                latest_created_at: latest.created_at,
                versions,
            });
        }
        groups.sort_by_key(|g| std::cmp::Reverse(g.latest_created_at));
        Ok(groups)
    }

    pub async fn delete_remote_version(
        &self,
        game_id: &str,
        version_id: &str,
    ) -> Result<(), BodyArchiveError> {
        let man_remote = format!("{BODIES_PREFIX}/{game_id}/{version_id}.manifest.json");
        let zip_remote = format!("{BODIES_PREFIX}/{game_id}/{version_id}.zip");
        if let Ok(wire) = self.storage.read(&man_remote).await {
            if let Ok(plain) = self.codec.decode(&man_remote, &wire) {
                if let Ok(manifest) = serde_json::from_slice::<RemoteBodyManifest>(&plain) {
                    for vol in manifest.volumes {
                        let vol_remote = format!("{BODIES_PREFIX}/{game_id}/{}", vol.remote_name);
                        let _ = self.storage.delete(&vol_remote).await;
                    }
                }
            }
        }
        self.storage.delete(&man_remote).await?;
        let _ = self.storage.delete(&zip_remote).await;
        Ok(())
    }

    pub async fn install_remote_body(
        &self,
        game_id: &str,
        version_id: &str,
        target_dir: &Path,
    ) -> Result<BodyInstallReport, BodyArchiveError> {
        self.install_remote_body_with_progress(game_id, version_id, target_dir, None)
            .await
    }

    pub async fn install_remote_body_with_progress(
        &self,
        game_id: &str,
        version_id: &str,
        target_dir: &Path,
        on_progress: Option<BodyProgressFn>,
    ) -> Result<BodyInstallReport, BodyArchiveError> {
        let tmp = tempfile::tempdir()?;
        let store = StagingStore::new(tmp.path().join("index"));
        let now = now_unix();
        let mut rec = BodyTransferRecord {
            transfer_id: Uuid::new_v4().to_string(),
            game_id: game_id.to_string(),
            game_name: game_id.to_string(),
            remote_id: "default".to_string(),
            direction: BodyTransferDirection::Install,
            status: BodyTransferStatus::Queued,
            phase: BodyTransferPhase::Queued,
            stage: "正在准备下载安装...".to_string(),
            percent: 0,
            done_bytes: 0,
            total_bytes: 0,
            speed_bytes_per_sec: 0,
            done_files: 0,
            total_files: 0,
            source_dir: None,
            executable_rel: None,
            target_dir: Some(target_dir.to_path_buf()),
            version_id: Some(version_id.to_string()),
            payload_dir: None,
            archive_path: None,
            archive_ready: false,
            archive_bytes: 0,
            total_raw_bytes: 0,
            archive_blake3: None,
            excluded_patterns: Vec::new(),
            uploaded_volumes: Vec::new(),
            multipart_resume: None,
            staging_bytes: 0,
            error_message: None,
            created_at: now,
            updated_at: now,
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let updater = on_progress.map(record_to_progress_bridge);
        let (_, report) = self
            .run_staged_install(&store, &mut rec, None, cancel, updater)
            .await?;
        Ok(report)
    }
}

pub(crate) fn map_sync_err(err: SyncError) -> BodyArchiveError {
    match err {
        SyncError::Cancelled => BodyArchiveError::Cancelled,
        other => BodyArchiveError::Sync(other),
    }
}

pub(crate) fn emit_record(on_update: &Option<RecordUpdateFn>, rec: &BodyTransferRecord) {
    if let Some(cb) = on_update {
        cb(rec);
    }
}

pub(crate) fn finalize_error_record(
    store: &StagingStore,
    rec: &mut BodyTransferRecord,
    err: &BodyArchiveError,
    on_update: &Option<RecordUpdateFn>,
) {
    rec.staging_bytes = compute_record_staging_bytes(rec);
    rec.speed_bytes_per_sec = 0;
    rec.updated_at = now_unix();
    match err {
        BodyArchiveError::Cancelled => {
            rec.status = BodyTransferStatus::Cancelled;
            rec.error_message = None;
            rec.stage = if rec.archive_ready {
                "任务已取消（已保留本地暂存归档，可直接续传或清理）".to_string()
            } else {
                "任务已取消".to_string()
            };
        }
        other => {
            rec.status = BodyTransferStatus::Failed;
            rec.error_message = Some(other.to_string());
            rec.stage = format!("传输中断：{other}");
        }
    }
    let _ = store.save_record(rec);
    emit_record(on_update, rec);
}

fn record_to_progress_bridge(cb: BodyProgressFn) -> RecordUpdateFn {
    Arc::new(move |rec: &BodyTransferRecord| {
        cb(BodyTransferProgress {
            phase: rec.phase.as_str().to_string(),
            stage: rec.stage.clone(),
            done_bytes: rec.done_bytes,
            total_bytes: rec.total_bytes,
            done_files: rec.done_files,
            total_files: rec.total_files,
            percent: rec.percent,
        });
    })
}
