use gamesaver_sync_engine::{MultipartResumeState, SyncError};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use thiserror::Error;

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

    #[error("传输任务已取消")]
    Cancelled,

    #[error("磁盘空间不足（目录 {path} 需要约 {required_mb} MB，当前剩余 {available_mb} MB）")]
    InsufficientDiskSpace {
        path: String,
        required_mb: u64,
        available_mb: u64,
    },

    #[error("该游戏已有正在执行的本体传输任务：{0}")]
    TransferAlreadyRunning(String),

    #[error("传输任务不存在：{0}")]
    TransferNotFound(String),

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

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RemoteBodyVolume {
    pub index: usize,
    pub remote_name: String,
    pub bytes: u64,
    pub blake3: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteBodyManifest {
    pub format_version: u32,
    pub game_id: String,
    pub version_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version_label: Option<String>,
    pub display_name: String,
    pub executable_rel: String,
    pub file_count: usize,
    pub total_raw_bytes: u64,
    pub archive_bytes: u64,
    pub archive_blake3: String,
    pub excluded_patterns: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub volumes: Vec<RemoteBodyVolume>,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BodyTransferDirection {
    Upload,
    Install,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BodyTransferStatus {
    Queued,
    Running,
    Completed,
    Failed,
    Cancelled,
    Interrupted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BodyTransferPhase {
    Queued,
    Scanning,
    Packaging,
    Hashing,
    Uploading,
    Downloading,
    Verifying,
    Extracting,
    Committing,
    Finalizing,
    Cleaning,
    Done,
}

impl BodyTransferPhase {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Scanning => "scanning",
            Self::Packaging => "packaging",
            Self::Hashing => "hashing",
            Self::Uploading => "uploading",
            Self::Downloading => "downloading",
            Self::Verifying => "verifying",
            Self::Extracting => "extracting",
            Self::Committing => "committing",
            Self::Finalizing => "finalizing",
            Self::Cleaning => "cleaning",
            Self::Done => "done",
        }
    }
}

/// 持久化本体传输任务状态记录（支持崩溃恢复、阶段级断点续传与暂存清理）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BodyTransferRecord {
    pub transfer_id: String,
    pub game_id: String,
    pub game_name: String,
    pub remote_id: String,
    pub direction: BodyTransferDirection,
    pub status: BodyTransferStatus,
    pub phase: BodyTransferPhase,
    pub stage: String,
    pub percent: u8,
    pub done_bytes: u64,
    pub total_bytes: u64,
    #[serde(default)]
    pub speed_bytes_per_sec: u64,
    pub done_files: usize,
    pub total_files: usize,
    #[serde(default)]
    pub source_dir: Option<PathBuf>,
    #[serde(default)]
    pub executable_rel: Option<String>,
    #[serde(default)]
    pub target_dir: Option<PathBuf>,
    #[serde(default)]
    pub version_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version_label: Option<String>,
    #[serde(default)]
    pub payload_dir: Option<PathBuf>,
    #[serde(default)]
    pub archive_path: Option<PathBuf>,
    #[serde(default)]
    pub archive_ready: bool,
    #[serde(default)]
    pub archive_bytes: u64,
    #[serde(default)]
    pub total_raw_bytes: u64,
    #[serde(default)]
    pub archive_blake3: Option<String>,
    #[serde(default)]
    pub excluded_patterns: Vec<String>,
    #[serde(default)]
    pub uploaded_volumes: Vec<RemoteBodyVolume>,
    #[serde(default)]
    pub multipart_resume: Option<MultipartResumeState>,
    #[serde(default)]
    pub staging_bytes: u64,
    #[serde(default)]
    pub error_message: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

pub type RecordUpdateFn = Arc<dyn Fn(&BodyTransferRecord) + Send + Sync>;

pub(crate) fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}
