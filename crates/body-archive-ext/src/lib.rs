use bytes::Bytes;
use gamesaver_sync_engine::{
    BodyExclusionProvider, PayloadCodec, RemoteStorage, SyncError, TransferProgressFn,
};
use globset::{Glob, GlobSet, GlobSetBuilder};
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::{Cursor, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use thiserror::Error;
use uuid::Uuid;
use walkdir::WalkDir;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

const BODIES_PREFIX: &str = "gamesaver-v2/bodies";

#[derive(Debug, Error)]
pub enum BodyArchiveError {
    #[error("游戏本体目录不存在：{0}")]
    SourceNotFound(String),

    #[error("远端本体包不存在：{game_id}/{version_id}")]
    RemoteVersionNotFound { game_id: String, version_id: String },

    #[error("本体包完整性校验失败（期望 {expected}，实际 {actual}）")]
    IntegrityMismatch { expected: String, actual: String },

    #[error("归档内发现非法路径遍历项：{0}")]
    UnsafeArchiveEntry(String),

    #[error("同步层错误：{0}")]
    Sync(#[from] SyncError),

    #[error("规则排除查询失败：{0}")]
    Rule(#[from] gamesaver_rule_engine::RuleEngineError),

    #[error("ZIP 压缩/解压错误：{0}")]
    Zip(#[from] zip::result::ZipError),

    #[error("JSON 错误：{0}")]
    Json(#[from] serde_json::Error),

    #[error("IO 错误：{0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteBodyManifest {
    pub format_version: u32,
    pub game_id: String,
    pub version_id: String,
    pub display_name: String,
    pub executable_rel: String,
    pub file_count: usize,
    pub total_raw_bytes: u64,
    pub archive_bytes: u64,
    pub archive_blake3: String,
    pub excluded_patterns: Vec<String>,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BodyInstallReport {
    pub game_id: String,
    pub version_id: String,
    pub install_dir: PathBuf,
    pub extracted_files: usize,
    pub executable_rel: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BodyTransferProgress {
    pub phase: String,
    pub stage: String,
    pub done_bytes: u64,
    pub total_bytes: u64,
    pub done_files: usize,
    pub total_files: usize,
    pub percent: u8,
}

pub type BodyProgressFn = Arc<dyn Fn(BodyTransferProgress) + Send + Sync>;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteBodyGameGroup {
    pub game_id: String,
    pub display_name: String,
    pub executable_rel: String,
    pub latest_version_id: String,
    pub latest_archive_bytes: u64,
    pub latest_total_raw_bytes: u64,
    pub latest_file_count: usize,
    pub latest_created_at: i64,
    pub versions: Vec<RemoteBodyManifest>,
}

/// 彻底解耦的可选扩展模块（ADR-007）：
/// - 只通过 `BodyExclusionProvider` 单向读取 `<gameRoot>` 内受保护存档排除规则；
/// - 复用 `RemoteStorage` + `PayloadCodec`（自动继承多云后端与可选 E2E 加密）；
/// - 远端隔离在 `gamesaver-v2/bodies/<game_id>/` 下，绝不污染存档目录。
pub struct BodyArchiveService {
    storage: Arc<dyn RemoteStorage>,
    codec: Arc<dyn PayloadCodec>,
    exclusions: Arc<dyn BodyExclusionProvider>,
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
        }
    }

    pub async fn package_and_upload(
        &self,
        game_id: &str,
        display_name: &str,
        install_root: &Path,
        executable_rel: &str,
    ) -> Result<RemoteBodyManifest, BodyArchiveError> {
        self.package_and_upload_with_progress(game_id, display_name, install_root, executable_rel, None)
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
        if !install_root.is_dir() {
            return Err(BodyArchiveError::SourceNotFound(
                install_root.display().to_string(),
            ));
        }
        let emit = |p: BodyTransferProgress| {
            if let Some(cb) = &on_progress {
                cb(p);
            }
        };
        emit(BodyTransferProgress {
            phase: "scanning".into(),
            stage: "正在扫描本体目录并排除受保护存档...".into(),
            done_bytes: 0,
            total_bytes: 0,
            done_files: 0,
            total_files: 0,
            percent: 2,
        });

        let mut excluded_patterns = self.exclusions.protected_relative_exclusions(game_id)?;
        excluded_patterns.extend(
            ["**/*.log", "**/*.tmp", "**/*.dmp", "**/Crashpad/**"]
                .into_iter()
                .map(ToString::to_string),
        );
        excluded_patterns.sort();
        excluded_patterns.dedup();
        let exclude_set = build_ci_globset(&excluded_patterns);

        let root_owned = install_root.to_path_buf();
        let pack_cb = on_progress.clone();
        let (zip_bytes, file_count, total_raw_bytes, archive_blake3) =
            tokio::task::spawn_blocking(move || -> Result<(Vec<u8>, usize, u64, String), BodyArchiveError> {
                let mut candidates: Vec<(PathBuf, String, u64)> = Vec::new();
                let mut est_raw_bytes = 0u64;
                for entry in WalkDir::new(&root_owned)
                    .follow_links(false)
                    .into_iter()
                    .flatten()
                {
                    if !entry.file_type().is_file() {
                        continue;
                    }
                    let Ok(rel) = entry.path().strip_prefix(&root_owned) else {
                        continue;
                    };
                    let rel_str = rel.to_string_lossy().replace('\\', "/");
                    if exclude_set
                        .as_ref()
                        .map(|g| g.is_match(rel_str.to_ascii_lowercase()))
                        .unwrap_or(false)
                    {
                        continue;
                    }
                    let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
                    est_raw_bytes = est_raw_bytes.saturating_add(size);
                    candidates.push((entry.path().to_path_buf(), rel_str, size));
                }

                let total_files = candidates.len();
                let mut zip_buf = Cursor::new(Vec::<u8>::new());
                let mut file_count = 0usize;
                let mut total_raw_bytes = 0u64;
                let mut last_reported_bytes = 0u64;
                {
                    let mut writer = ZipWriter::new(&mut zip_buf);
                    let options = SimpleFileOptions::default()
                        .compression_method(CompressionMethod::Deflated)
                        .unix_permissions(0o644);

                    for (abs_path, rel_str, _) in candidates {
                        let data = fs::read(&abs_path)?;
                        total_raw_bytes = total_raw_bytes.saturating_add(data.len() as u64);
                        writer.start_file(&rel_str, options)?;
                        writer.write_all(&data)?;
                        file_count += 1;
                        if let Some(cb) = &pack_cb {
                            if file_count == total_files
                                || file_count.is_multiple_of(12)
                                || total_raw_bytes.saturating_sub(last_reported_bytes) >= 4 * 1024 * 1024
                            {
                                last_reported_bytes = total_raw_bytes;
                                let ratio = if est_raw_bytes > 0 {
                                    (total_raw_bytes as f64 / est_raw_bytes as f64).min(1.0)
                                } else {
                                    1.0
                                };
                                let pct = 5 + (ratio * 35.0) as u8;
                                cb(BodyTransferProgress {
                                    phase: "packaging".into(),
                                    stage: format!(
                                        "正在打包纯净本体（已排除存档）：{file_count}/{total_files} 文件"
                                    ),
                                    done_bytes: total_raw_bytes,
                                    total_bytes: est_raw_bytes.max(total_raw_bytes),
                                    done_files: file_count,
                                    total_files,
                                    percent: pct.min(40),
                                });
                            }
                        }
                    }
                    writer.finish()?;
                }

                let zip_bytes = zip_buf.into_inner();
                if let Some(cb) = &pack_cb {
                    cb(BodyTransferProgress {
                        phase: "hashing".into(),
                        stage: "正在计算 BLAKE3 完整性校验...".into(),
                        done_bytes: zip_bytes.len() as u64,
                        total_bytes: zip_bytes.len() as u64,
                        done_files: file_count,
                        total_files,
                        percent: 43,
                    });
                }
                let archive_blake3 = blake3::hash(&zip_bytes).to_hex().to_string();
                Ok((zip_bytes, file_count, total_raw_bytes, archive_blake3))
            })
            .await
            .map_err(|e| BodyArchiveError::Io(std::io::Error::other(e.to_string())))??;

        let version_id = Uuid::new_v4().to_string();
        let manifest = RemoteBodyManifest {
            format_version: 1,
            game_id: game_id.to_string(),
            version_id: version_id.clone(),
            display_name: display_name.to_string(),
            executable_rel: executable_rel.replace('\\', "/"),
            file_count,
            total_raw_bytes,
            archive_bytes: zip_bytes.len() as u64,
            archive_blake3,
            excluded_patterns,
            created_at: now_unix(),
        };

        // 先上传本体 ZIP 归档（实时上报分片上传字节进度），再上传 manifest（原子可见）
        let zip_remote = format!("{BODIES_PREFIX}/{game_id}/{version_id}.zip");
        let enc_zip = self.codec.encode(&zip_remote, &zip_bytes)?;
        let upload_cb: Option<TransferProgressFn> = on_progress.as_ref().map(|cb| {
            let cb = cb.clone();
            Arc::new(move |done: u64, total: u64| {
                let ratio = if total > 0 {
                    (done as f64 / total as f64).min(1.0)
                } else {
                    1.0
                };
                let pct = 45 + (ratio * 50.0) as u8;
                cb(BodyTransferProgress {
                    phase: "uploading".into(),
                    stage: format!("正在分片上传纯净本体归档 ({pct}%)"),
                    done_bytes: done,
                    total_bytes: total,
                    done_files: file_count,
                    total_files: file_count,
                    percent: pct.min(95),
                });
            }) as TransferProgressFn
        });
        self.storage
            .write_with_progress(&zip_remote, enc_zip, upload_cb)
            .await?;

        emit(BodyTransferProgress {
            phase: "finalizing".into(),
            stage: "正在写入云端版本清单与封面目录...".into(),
            done_bytes: manifest.archive_bytes,
            total_bytes: manifest.archive_bytes,
            done_files: file_count,
            total_files: file_count,
            percent: 97,
        });

        let man_remote = format!("{BODIES_PREFIX}/{game_id}/{version_id}.manifest.json");
        let man_raw = serde_json::to_vec_pretty(&manifest)?;
        let enc_man = self.codec.encode(&man_remote, &man_raw)?;
        self.storage.write(&man_remote, enc_man).await?;

        Ok(manifest)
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

    /// 扫描云端 `gamesaver-v2/bodies/` 下全部已上传本体的游戏与版本，供商店卡片墙直接浏览与新机一键下载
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
        groups.sort_by(|a, b| {
            b.latest_created_at
                .cmp(&a.latest_created_at)
                .then(a.display_name.cmp(&b.display_name))
        });
        Ok(groups)
    }

    /// 删除云端指定的某个游戏本体版本包及其清单（绝不影响本地文件与存档）
    pub async fn delete_remote_version(
        &self,
        game_id: &str,
        version_id: &str,
    ) -> Result<(), BodyArchiveError> {
        let man_remote = format!("{BODIES_PREFIX}/{game_id}/{version_id}.manifest.json");
        let zip_remote = format!("{BODIES_PREFIX}/{game_id}/{version_id}.zip");
        for path in [man_remote, zip_remote] {
            match self.storage.delete(&path).await {
                Ok(()) | Err(SyncError::NotFound(_)) => {}
                Err(e) => return Err(BodyArchiveError::Sync(e)),
            }
        }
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
        let emit = |p: BodyTransferProgress| {
            if let Some(cb) = &on_progress {
                cb(p);
            }
        };
        emit(BodyTransferProgress {
            phase: "downloading".into(),
            stage: "正在读取云端本体版本清单...".into(),
            done_bytes: 0,
            total_bytes: 0,
            done_files: 0,
            total_files: 0,
            percent: 3,
        });

        let man_remote = format!("{BODIES_PREFIX}/{game_id}/{version_id}.manifest.json");
        let man_wire = self.storage.read(&man_remote).await.map_err(|e| match e {
            SyncError::NotFound(_) => BodyArchiveError::RemoteVersionNotFound {
                game_id: game_id.to_string(),
                version_id: version_id.to_string(),
            },
            other => BodyArchiveError::Sync(other),
        })?;
        let man_plain = self.codec.decode(&man_remote, &man_wire)?;
        let manifest: RemoteBodyManifest = serde_json::from_slice(&man_plain)?;

        let zip_remote = format!("{BODIES_PREFIX}/{game_id}/{version_id}.zip");
        let expected_archive_bytes = manifest.archive_bytes;
        let expected_files = manifest.file_count;
        let dl_cb: Option<TransferProgressFn> = on_progress.as_ref().map(|cb| {
            let cb = cb.clone();
            Arc::new(move |done: u64, total: u64| {
                let denom = total.max(expected_archive_bytes);
                let ratio = if denom > 0 {
                    (done as f64 / denom as f64).min(1.0)
                } else {
                    0.5
                };
                let pct = 5 + (ratio * 60.0) as u8;
                cb(BodyTransferProgress {
                    phase: "downloading".into(),
                    stage: format!("正在下载云端纯净本体 ({pct}%)"),
                    done_bytes: done,
                    total_bytes: denom,
                    done_files: 0,
                    total_files: expected_files,
                    percent: pct.min(65),
                });
            }) as TransferProgressFn
        });
        let zip_wire = self.storage.read_with_progress(&zip_remote, dl_cb).await?;
        let zip_plain: Bytes = self.codec.decode(&zip_remote, &zip_wire)?;

        emit(BodyTransferProgress {
            phase: "verifying".into(),
            stage: "正在校验 BLAKE3 完整性...".into(),
            done_bytes: zip_plain.len() as u64,
            total_bytes: zip_plain.len() as u64,
            done_files: 0,
            total_files: expected_files,
            percent: 68,
        });

        let actual = blake3::hash(&zip_plain).to_hex().to_string();
        if actual != manifest.archive_blake3 {
            return Err(BodyArchiveError::IntegrityMismatch {
                expected: manifest.archive_blake3,
                actual,
            });
        }

        let target_owned = target_dir.to_path_buf();
        let extract_cb = on_progress.clone();
        let total_raw_bytes = manifest.total_raw_bytes;
        let extracted_files = tokio::task::spawn_blocking(move || -> Result<usize, BodyArchiveError> {
            fs::create_dir_all(&target_owned)?;
            let mut archive = ZipArchive::new(Cursor::new(zip_plain.as_ref()))?;
            let total_entries = archive.len();
            let mut extracted_files = 0usize;
            let mut written_bytes = 0u64;

            for idx in 0..total_entries {
                let mut file = archive.by_index(idx)?;
                let name = file.name().to_string();
                let safe_rel = validate_safe_rel_path(&name)?;
                let dest = target_owned.join(safe_rel);
                if file.is_dir() {
                    fs::create_dir_all(&dest)?;
                    continue;
                }
                if let Some(parent) = dest.parent() {
                    fs::create_dir_all(parent)?;
                }
                let mut content = Vec::new();
                file.read_to_end(&mut content)?;
                written_bytes = written_bytes.saturating_add(content.len() as u64);
                let mut out = File::create(&dest)?;
                out.write_all(&content)?;
                extracted_files += 1;

                if let Some(cb) = &extract_cb {
                    if extracted_files == expected_files || extracted_files.is_multiple_of(12) {
                        let ratio = if total_entries > 0 {
                            ((idx + 1) as f64 / total_entries as f64).min(1.0)
                        } else {
                            1.0
                        };
                        let pct = 70 + (ratio * 24.0) as u8;
                        cb(BodyTransferProgress {
                            phase: "extracting".into(),
                            stage: format!(
                                "正在解压本体文件：{extracted_files}/{}",
                                expected_files.max(extracted_files)
                            ),
                            done_bytes: written_bytes,
                            total_bytes: total_raw_bytes.max(written_bytes),
                            done_files: extracted_files,
                            total_files: expected_files.max(extracted_files),
                            percent: pct.min(94),
                        });
                    }
                }
            }
            Ok(extracted_files)
        })
        .await
        .map_err(|e| BodyArchiveError::Io(std::io::Error::other(e.to_string())))??;

        Ok(BodyInstallReport {
            game_id: game_id.to_string(),
            version_id: version_id.to_string(),
            install_dir: target_dir.to_path_buf(),
            extracted_files,
            executable_rel: manifest.executable_rel,
        })
    }
}

fn validate_safe_rel_path(raw: &str) -> Result<PathBuf, BodyArchiveError> {
    let p = Path::new(raw);
    let mut clean = PathBuf::new();
    for c in p.components() {
        match c {
            Component::Normal(part) => clean.push(part),
            Component::CurDir => {}
            _ => return Err(BodyArchiveError::UnsafeArchiveEntry(raw.to_string())),
        }
    }
    if clean.as_os_str().is_empty() {
        return Err(BodyArchiveError::UnsafeArchiveEntry(raw.to_string()));
    }
    Ok(clean)
}

fn build_ci_globset(patterns: &[String]) -> Option<GlobSet> {
    if patterns.is_empty() { return None; }
    let mut builder = GlobSetBuilder::new();
    for p in patterns {
        if let Ok(g) = Glob::new(&p.to_ascii_lowercase()) { builder.add(g); }
    }
    builder.build().ok()
}

fn now_unix() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}
