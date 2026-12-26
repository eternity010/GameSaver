use crate::error::SyncError;
use async_trait::async_trait;
use bytes::Bytes;
use opendal::{ErrorKind, Operator};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

pub const DEFAULT_TARGET_PACK_BYTES: usize = 16 * 1024 * 1024;

/// 远端读写进度回调：`(done_bytes, total_bytes)`（当 `total_bytes == 0` 时表示总长未知）
pub type TransferProgressFn = Arc<dyn Fn(u64, u64) + Send + Sync>;

/// 传输任务协作式取消标记
pub type CancelFlag = Arc<AtomicBool>;

/// 分片上传断点续传检查点（如百度网盘 4 MiB 分片 `upload_id` + 已成功分片序号）
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MultipartResumeState {
    pub upload_id: String,
    pub uploaded_parts: Vec<usize>,
    pub total_parts: usize,
}

/// 分片续传检查点持久化回调
pub type ResumeCheckpointFn = Arc<dyn Fn(&MultipartResumeState) + Send + Sync>;

/// 流式文件传输选项（进度、取消令牌与分片续传检查点）
#[derive(Clone, Default)]
pub struct FileTransferOptions {
    pub on_progress: Option<TransferProgressFn>,
    pub cancel: Option<CancelFlag>,
    pub resume: Option<MultipartResumeState>,
    pub on_checkpoint: Option<ResumeCheckpointFn>,
}

impl FileTransferOptions {
    pub fn is_cancelled(&self) -> bool {
        self.cancel
            .as_ref()
            .map(|flag| flag.load(Ordering::Relaxed))
            .unwrap_or(false)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct RemoteCapabilities {
    pub supports_range_read: bool,
    pub target_pack_bytes: usize,
    pub max_concurrency: usize,
    pub rate_limited: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteEntry {
    pub path: String,
    pub size: u64,
    pub etag: Option<String>,
    pub mtime_unix: Option<i64>,
    pub is_dir: bool,
}

#[async_trait]
pub trait RemoteStorage: Send + Sync {
    fn driver_name(&self) -> &'static str;
    fn capabilities(&self) -> RemoteCapabilities;

    async fn list(&self, prefix: &str) -> Result<Vec<RemoteEntry>, SyncError>;
    async fn head(&self, path: &str) -> Result<Option<RemoteEntry>, SyncError>;
    async fn read(&self, path: &str) -> Result<Bytes, SyncError>;
    async fn read_with_progress(
        &self,
        path: &str,
        on_progress: Option<TransferProgressFn>,
    ) -> Result<Bytes, SyncError> {
        let data = self.read(path).await?;
        let total = data.len() as u64;
        if let Some(cb) = on_progress {
            cb(total, total);
        }
        Ok(data)
    }
    async fn read_range(&self, path: &str, offset: u64, len: u64) -> Result<Bytes, SyncError>;
    async fn write(&self, path: &str, data: Bytes) -> Result<(), SyncError>;
    async fn write_with_progress(
        &self,
        path: &str,
        data: Bytes,
        on_progress: Option<TransferProgressFn>,
    ) -> Result<(), SyncError> {
        let total = data.len() as u64;
        if let Some(cb) = &on_progress {
            cb(0, total);
        }
        self.write(path, data).await?;
        if let Some(cb) = &on_progress {
            cb(total, total);
        }
        Ok(())
    }
    /// 从本地磁盘文件上传到远端（支持进度、取消与分片续传检查点）
    async fn write_file(
        &self,
        remote_path: &str,
        local_path: &Path,
        opts: FileTransferOptions,
    ) -> Result<(), SyncError> {
        if opts.is_cancelled() {
            return Err(SyncError::Cancelled);
        }
        let path_owned = local_path.to_path_buf();
        let data = tokio::task::spawn_blocking(move || std::fs::read(&path_owned))
            .await
            .map_err(|e| SyncError::Storage(format!("读取本地暂存文件失败：{e}")))??;
        if opts.is_cancelled() {
            return Err(SyncError::Cancelled);
        }
        self.write_with_progress(remote_path, Bytes::from(data), opts.on_progress)
            .await
    }
    /// 从远端流式下载到本地磁盘文件（支持进度与取消）
    async fn read_to_file(
        &self,
        remote_path: &str,
        local_path: &Path,
        opts: FileTransferOptions,
    ) -> Result<u64, SyncError> {
        if opts.is_cancelled() {
            return Err(SyncError::Cancelled);
        }
        let data = self
            .read_with_progress(remote_path, opts.on_progress.clone())
            .await?;
        if opts.is_cancelled() {
            return Err(SyncError::Cancelled);
        }
        let len = data.len() as u64;
        let path_owned = local_path.to_path_buf();
        tokio::task::spawn_blocking(move || -> std::io::Result<()> {
            if let Some(parent) = path_owned.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&path_owned, &data)
        })
        .await
        .map_err(|e| SyncError::Storage(format!("写入本地暂存文件失败：{e}")))??;
        Ok(len)
    }
    async fn delete(&self, path: &str) -> Result<(), SyncError>;
}

/// 基于 Apache OpenDAL 的统一多后端驱动（WebDAV / S3 / R2 / OSS / OneDrive / LocalFs / SMB）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "driver", rename_all = "snake_case")]
pub enum OpenDalDriverConfig {
    Fs {
        root: String,
    },
    Memory,
    S3 {
        bucket: String,
        region: String,
        endpoint: Option<String>,
        root: Option<String>,
        access_key_id: String,
        secret_access_key: String,
    },
    Webdav {
        endpoint: String,
        root: Option<String>,
        username: String,
        password: String,
    },
    Onedrive {
        root: Option<String>,
        access_token: String,
    },
}

pub struct OpenDalStorage {
    driver: &'static str,
    op: Operator,
    caps: RemoteCapabilities,
}

impl OpenDalStorage {
    pub fn from_config(cfg: &OpenDalDriverConfig) -> Result<Self, SyncError> {
        match cfg {
            OpenDalDriverConfig::Fs { root } => {
                std::fs::create_dir_all(Path::new(root))?;
                let builder = opendal::services::Fs::default().root(root);
                let op = Operator::new(builder)
                    .map_err(|e| SyncError::Storage(e.to_string()))?
                    .finish();
                Ok(Self {
                    driver: "fs",
                    op,
                    caps: RemoteCapabilities {
                        supports_range_read: true,
                        target_pack_bytes: DEFAULT_TARGET_PACK_BYTES,
                        max_concurrency: 4,
                        rate_limited: false,
                    },
                })
            }
            OpenDalDriverConfig::Memory => {
                let op = Operator::new(opendal::services::Memory::default())
                    .map_err(|e| SyncError::Storage(e.to_string()))?
                    .finish();
                Ok(Self {
                    driver: "memory",
                    op,
                    caps: RemoteCapabilities {
                        supports_range_read: true,
                        target_pack_bytes: DEFAULT_TARGET_PACK_BYTES,
                        max_concurrency: 8,
                        rate_limited: false,
                    },
                })
            }
            OpenDalDriverConfig::S3 {
                bucket,
                region,
                endpoint,
                root,
                access_key_id,
                secret_access_key,
            } => {
                let mut builder = opendal::services::S3::default()
                    .bucket(bucket)
                    .region(region)
                    .access_key_id(access_key_id)
                    .secret_access_key(secret_access_key);
                if let Some(ep) = endpoint.as_deref().filter(|s| !s.is_empty()) {
                    builder = builder.endpoint(ep);
                }
                if let Some(r) = root.as_deref().filter(|s| !s.is_empty()) {
                    builder = builder.root(r);
                }
                let op = Operator::new(builder)
                    .map_err(|e| SyncError::Storage(e.to_string()))?
                    .finish();
                Ok(Self {
                    driver: "s3",
                    op,
                    caps: RemoteCapabilities {
                        supports_range_read: true,
                        target_pack_bytes: DEFAULT_TARGET_PACK_BYTES,
                        max_concurrency: 6,
                        rate_limited: false,
                    },
                })
            }
            OpenDalDriverConfig::Webdav {
                endpoint,
                root,
                username,
                password,
            } => {
                let mut builder = opendal::services::Webdav::default()
                    .endpoint(endpoint)
                    .username(username)
                    .password(password);
                if let Some(r) = root.as_deref().filter(|s| !s.is_empty()) {
                    builder = builder.root(r);
                }
                let op = Operator::new(builder)
                    .map_err(|e| SyncError::Storage(e.to_string()))?
                    .finish();
                Ok(Self {
                    driver: "webdav",
                    op,
                    caps: RemoteCapabilities {
                        supports_range_read: true,
                        target_pack_bytes: DEFAULT_TARGET_PACK_BYTES,
                        max_concurrency: 3,
                        rate_limited: false,
                    },
                })
            }
            OpenDalDriverConfig::Onedrive { root, access_token } => {
                let mut builder = opendal::services::Onedrive::default().access_token(access_token);
                if let Some(r) = root.as_deref().filter(|s| !s.is_empty()) {
                    builder = builder.root(r);
                }
                let op = Operator::new(builder)
                    .map_err(|e| SyncError::Storage(e.to_string()))?
                    .finish();
                Ok(Self {
                    driver: "onedrive",
                    op,
                    caps: RemoteCapabilities {
                        supports_range_read: true,
                        target_pack_bytes: DEFAULT_TARGET_PACK_BYTES,
                        max_concurrency: 2,
                        rate_limited: true,
                    },
                })
            }
        }
    }
}

#[async_trait]
impl RemoteStorage for OpenDalStorage {
    fn driver_name(&self) -> &'static str {
        self.driver
    }

    fn capabilities(&self) -> RemoteCapabilities {
        self.caps
    }

    async fn list(&self, prefix: &str) -> Result<Vec<RemoteEntry>, SyncError> {
        let norm = normalize_dir_prefix(prefix);
        let entries = match self.op.list(&norm).await {
            Ok(list) => list,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(map_opendal_err(e)),
        };

        let mut out = Vec::new();
        for entry in entries {
            let path = entry.path().trim_start_matches('/').to_string();
            if path.is_empty() || path.trim_end_matches('/') == norm.trim_end_matches('/') {
                continue;
            }
            let meta = entry.metadata();
            let is_dir = meta.is_dir();
            let size = if is_dir {
                0
            } else if meta.content_length() > 0 {
                meta.content_length()
            } else {
                self.op
                    .stat(&path)
                    .await
                    .map(|m| m.content_length())
                    .unwrap_or(0)
            };
            out.push(RemoteEntry {
                path,
                size,
                etag: meta.etag().map(ToString::to_string),
                mtime_unix: meta.last_modified().map(|t| t.timestamp()),
                is_dir,
            });
        }
        out.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(out)
    }

    async fn head(&self, path: &str) -> Result<Option<RemoteEntry>, SyncError> {
        let norm = normalize_rel_path(path);
        match self.op.stat(&norm).await {
            Ok(meta) => Ok(Some(RemoteEntry {
                path: norm,
                size: meta.content_length(),
                etag: meta.etag().map(ToString::to_string),
                mtime_unix: meta.last_modified().map(|t| t.timestamp()),
                is_dir: meta.is_dir(),
            })),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(map_opendal_err(e)),
        }
    }

    async fn read(&self, path: &str) -> Result<Bytes, SyncError> {
        let norm = normalize_rel_path(path);
        let buf = self.op.read(&norm).await.map_err(map_opendal_err)?;
        Ok(buf.to_bytes())
    }

    async fn read_range(&self, path: &str, offset: u64, len: u64) -> Result<Bytes, SyncError> {
        let norm = normalize_rel_path(path);
        let buf = self
            .op
            .read_with(&norm)
            .range(offset..offset.saturating_add(len))
            .await
            .map_err(map_opendal_err)?;
        Ok(buf.to_bytes())
    }

    async fn write(&self, path: &str, data: Bytes) -> Result<(), SyncError> {
        let norm = normalize_rel_path(path);
        self.op.write(&norm, data).await.map_err(map_opendal_err)?;
        Ok(())
    }

    async fn delete(&self, path: &str) -> Result<(), SyncError> {
        let norm = normalize_rel_path(path);
        match self.op.delete(&norm).await {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
            Err(e) => Err(map_opendal_err(e)),
        }
    }
}

/// 可配置故障注入与统计的内存后端（便于测试断点续传、Range 读取与整包缓存回退）
pub struct FaultInjectableMemoryStorage {
    files: Mutex<BTreeMap<String, Bytes>>,
    caps: RemoteCapabilities,
    fail_on_write_index: AtomicUsize, // 0 表示不注入失败
    write_count: AtomicUsize,
    range_read_count: AtomicUsize,
    full_read_count: AtomicUsize,
    list_count: AtomicUsize,
    head_count: AtomicUsize,
}

impl FaultInjectableMemoryStorage {
    pub fn new(supports_range_read: bool, target_pack_bytes: usize) -> Self {
        Self {
            files: Mutex::new(BTreeMap::new()),
            caps: RemoteCapabilities {
                supports_range_read,
                target_pack_bytes,
                max_concurrency: 4,
                rate_limited: false,
            },
            fail_on_write_index: AtomicUsize::new(0),
            write_count: AtomicUsize::new(0),
            range_read_count: AtomicUsize::new(0),
            full_read_count: AtomicUsize::new(0),
            list_count: AtomicUsize::new(0),
            head_count: AtomicUsize::new(0),
        }
    }

    /// 注入在第 N 次 write（1-based）时模拟断网失败一次
    pub fn fail_once_on_write(&self, nth: usize) {
        self.fail_on_write_index.store(nth, Ordering::SeqCst);
    }

    pub fn write_count(&self) -> usize {
        self.write_count.load(Ordering::SeqCst)
    }

    pub fn range_read_count(&self) -> usize {
        self.range_read_count.load(Ordering::SeqCst)
    }

    pub fn full_read_count(&self) -> usize {
        self.full_read_count.load(Ordering::SeqCst)
    }

    pub fn list_count(&self) -> usize {
        self.list_count.load(Ordering::SeqCst)
    }

    pub fn head_count(&self) -> usize {
        self.head_count.load(Ordering::SeqCst)
    }

    pub fn all_paths(&self) -> Vec<String> {
        self.files.lock().unwrap().keys().cloned().collect()
    }
}

#[async_trait]
impl RemoteStorage for FaultInjectableMemoryStorage {
    fn driver_name(&self) -> &'static str {
        "memory-mock"
    }

    fn capabilities(&self) -> RemoteCapabilities {
        self.caps
    }

    async fn list(&self, prefix: &str) -> Result<Vec<RemoteEntry>, SyncError> {
        self.list_count.fetch_add(1, Ordering::SeqCst);
        let norm = normalize_rel_path(prefix);
        let match_prefix = if norm.is_empty() {
            String::new()
        } else {
            format!("{}/", norm.trim_end_matches('/'))
        };
        let guard = self.files.lock().unwrap();
        let mut out = Vec::new();
        for (path, data) in guard.iter() {
            if match_prefix.is_empty() || path.starts_with(&match_prefix) {
                out.push(RemoteEntry {
                    path: path.clone(),
                    size: data.len() as u64,
                    etag: Some(blake3::hash(data).to_hex().to_string()),
                    mtime_unix: None,
                    is_dir: false,
                });
            }
        }
        Ok(out)
    }

    async fn head(&self, path: &str) -> Result<Option<RemoteEntry>, SyncError> {
        self.head_count.fetch_add(1, Ordering::SeqCst);
        let norm = normalize_rel_path(path);
        let guard = self.files.lock().unwrap();
        Ok(guard.get(&norm).map(|data| RemoteEntry {
            path: norm,
            size: data.len() as u64,
            etag: Some(blake3::hash(data).to_hex().to_string()),
            mtime_unix: None,
            is_dir: false,
        }))
    }

    async fn read(&self, path: &str) -> Result<Bytes, SyncError> {
        let norm = normalize_rel_path(path);
        self.full_read_count.fetch_add(1, Ordering::SeqCst);
        let guard = self.files.lock().unwrap();
        guard
            .get(&norm)
            .cloned()
            .ok_or_else(|| SyncError::NotFound(norm))
    }

    async fn read_range(&self, path: &str, offset: u64, len: u64) -> Result<Bytes, SyncError> {
        if !self.caps.supports_range_read {
            return Err(SyncError::UnsupportedOperation(
                "range read disabled".to_string(),
            ));
        }
        let norm = normalize_rel_path(path);
        self.range_read_count.fetch_add(1, Ordering::SeqCst);
        let guard = self.files.lock().unwrap();
        let data = guard
            .get(&norm)
            .ok_or_else(|| SyncError::NotFound(norm.clone()))?;
        let start = offset as usize;
        let end = (start + len as usize).min(data.len());
        if start > data.len() {
            return Err(SyncError::Storage("range out of bounds".into()));
        }
        Ok(data.slice(start..end))
    }

    async fn write(&self, path: &str, data: Bytes) -> Result<(), SyncError> {
        let idx = self.write_count.fetch_add(1, Ordering::SeqCst) + 1;
        let fail_at = self.fail_on_write_index.load(Ordering::SeqCst);
        if fail_at != 0 && idx == fail_at {
            self.fail_on_write_index.store(0, Ordering::SeqCst);
            return Err(SyncError::Storage(format!(
                "injected transient network drop at write #{idx}"
            )));
        }
        let norm = normalize_rel_path(path);
        self.files.lock().unwrap().insert(norm, data);
        Ok(())
    }

    async fn delete(&self, path: &str) -> Result<(), SyncError> {
        let norm = normalize_rel_path(path);
        self.files.lock().unwrap().remove(&norm);
        Ok(())
    }
}

pub fn normalize_rel_path(path: &str) -> String {
    path.trim()
        .replace('\\', "/")
        .trim_start_matches('/')
        .trim_end_matches('/')
        .to_string()
}

fn normalize_dir_prefix(prefix: &str) -> String {
    let clean = normalize_rel_path(prefix);
    if clean.is_empty() {
        "/".to_string()
    } else {
        format!("{clean}/")
    }
}

fn map_opendal_err(err: opendal::Error) -> SyncError {
    match err.kind() {
        ErrorKind::NotFound => SyncError::NotFound(err.to_string()),
        ErrorKind::PermissionDenied => SyncError::AuthFailed(err.to_string()),
        ErrorKind::RateLimited => SyncError::RateLimited(err.to_string()),
        ErrorKind::Unsupported => SyncError::UnsupportedOperation(err.to_string()),
        _ => SyncError::Storage(err.to_string()),
    }
}
