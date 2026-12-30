mod bootstrap;
mod conflict;
mod index_cache;
mod relation;
mod transfer;

/// 同步阶段实时进度回调：`(percent 0..=100, stage_description)`
pub type SyncStageProgressFn = Arc<dyn Fn(u8, &str) + Send + Sync>;

use crate::crypto::{AeadCodec, KdfParams, PayloadCodec, PlainCodec, RecoveryKey, RepoMetadata};
use crate::error::SyncError;
use crate::storage::RemoteStorage;
use bytes::Bytes;
use gamesaver_rule_engine::PlatformSource;
use gamesaver_save_vault::{RestoreReport, SnapshotDiff, Vault};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

const REPO_PREFIX: &str = "gamesaver-v2";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteBranchRef {
    pub format_version: u32,
    pub game_id: String,
    pub branch_name: String,
    pub device_id: String,
    pub device_name: String,
    pub tip_snapshot_id: String,
    pub recent_ancestors: Vec<String>,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteCatalogGameEntry {
    pub game_id: String,
    pub display_name: String,
    pub executable_rel: String,
    pub platform_source: String,
    pub platform_app_id: Option<String>,
    pub active_branch: String,
    pub rule_yaml: Option<String>,
    #[serde(default)]
    pub rule_source: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MergedRemoteCatalogGame {
    pub game_id: String,
    pub display_name: String,
    pub executable_rel: String,
    pub platform_source: String,
    pub platform_app_id: Option<String>,
    pub active_branch: String,
    pub has_rule: bool,
    pub rule_source: Option<String>,
    pub rule_yaml: Option<String>,
    pub from_device_name: String,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportCatalogGameReport {
    pub game_id: String,
    pub registered_new: bool,
    pub rule_applied: bool,
    pub saves_restored: bool,
    pub sync_outcome: Option<SyncExecutionOutcome>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteCatalogDeviceDoc {
    pub format_version: u32,
    pub device_id: String,
    pub device_name: String,
    pub updated_at: i64,
    pub games: Vec<RemoteCatalogGameEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DagRelation {
    UpToDate,
    Ahead {
        missing_remote_snapshots: Vec<String>,
    },
    Behind {
        target_tip: String,
        from_device: String,
    },
    Diverged {
        local_tip: String,
        remote_tips: Vec<RemoteBranchRef>,
        common_ancestor: Option<String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncStatusReport {
    pub game_id: String,
    pub branch_name: String,
    pub local_tip: Option<String>,
    pub relation: DagRelation,
    #[serde(default)]
    pub device_names: HashMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SyncExecutionOutcome {
    UpToDate,
    Pushed {
        tip_snapshot_id: String,
        uploaded_packs: usize,
        uploaded_objects: usize,
        uploaded_manifests: usize,
    },
    PulledFastForward {
        tip_snapshot_id: String,
        downloaded_objects: usize,
        workspace_updated: bool,
    },
    ConflictPreserved {
        local_tip: String,
        conflict_branches: Vec<String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncExecutionReport {
    pub game_id: String,
    pub branch_name: String,
    pub outcome: SyncExecutionOutcome,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConflictComparisonView {
    pub game_id: String,
    pub local_branch: String,
    pub conflict_branch: String,
    pub common_ancestor_id: Option<String>,
    pub local_tip_id: String,
    pub remote_tip_id: String,
    pub local_device_id: String,
    pub remote_device_id: String,
    pub local_updated_at: i64,
    pub remote_updated_at: i64,
    pub local_diff_from_base: SnapshotDiff,
    pub remote_diff_from_base: SnapshotDiff,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ConflictResolutionChoice {
    KeepLocalAndSupersede,
    AdoptRemoteAndSupersede,
    SplitIntoIndependentBranch { new_branch_name: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConflictResolutionResult {
    pub choice: ConflictResolutionChoice,
    pub merged_snapshot_id: Option<String>,
    pub restore_report: Option<RestoreReport>,
}

#[derive(Debug, Clone)]
pub struct BootstrapGameTarget {
    pub game_id: String,
    pub local_install_root: PathBuf,
    pub steam_id_override: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct BootstrapOptions {
    /// 将远端游戏匹配到本机对应安装目录与可选 `<steamId>` 覆盖映射
    pub local_targets: Vec<BootstrapGameTarget>,
    /// 若本机已有目标目录，是否立即拉取并恢复最新云端存档
    pub restore_saves: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BootstrapReport {
    pub discovered_remote_games: usize,
    pub registered_games: Vec<String>,
    pub restored_games: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct DeviceIdentity {
    pub device_id: String,
    pub device_name: String,
}

pub struct RemoteRepoHandle {
    pub metadata: RepoMetadata,
    pub codec: Arc<dyn PayloadCodec>,
    pub recovery_key: Option<RecoveryKey>,
}

/// 初始化或打开远端仓库（自动检测 `repo.json`，支持 E2E 口令解锁或恢复密钥解锁）
pub async fn init_or_open_remote_repo(
    storage: &dyn RemoteStorage,
    e2e_passphrase: Option<&str>,
    kdf_params: KdfParams,
) -> Result<RemoteRepoHandle, SyncError> {
    let repo_path = format!("{REPO_PREFIX}/repo.json");
    if storage.head(&repo_path).await?.is_some() {
        let raw = storage.read(&repo_path).await?;
        let metadata: RepoMetadata =
            serde_json::from_slice(&raw).map_err(|e| SyncError::Codec(e.to_string()))?;
        if metadata.e2e_enabled {
            let pass = e2e_passphrase.ok_or(SyncError::PassphraseRequired)?;
            let master = metadata.unlock_with_passphrase(pass)?;
            return Ok(RemoteRepoHandle {
                metadata,
                codec: Arc::new(AeadCodec::new(master)),
                recovery_key: None,
            });
        }
        return Ok(RemoteRepoHandle {
            metadata,
            codec: Arc::new(PlainCodec),
            recovery_key: None,
        });
    }

    // 远端尚无仓库：初始化 `repo.json`
    match e2e_passphrase {
        Some(pass) => {
            let (metadata, master, recovery) = RepoMetadata::new_encrypted(pass, kdf_params)?;
            let json = serde_json::to_vec_pretty(&metadata)
                .map_err(|e| SyncError::Codec(e.to_string()))?;
            storage.write(&repo_path, Bytes::from(json)).await?;
            Ok(RemoteRepoHandle {
                metadata,
                codec: Arc::new(AeadCodec::new(master)),
                recovery_key: Some(recovery),
            })
        }
        None => {
            let metadata = RepoMetadata::new_plain();
            let json = serde_json::to_vec_pretty(&metadata)
                .map_err(|e| SyncError::Codec(e.to_string()))?;
            storage.write(&repo_path, Bytes::from(json)).await?;
            Ok(RemoteRepoHandle {
                metadata,
                codec: Arc::new(PlainCodec),
                recovery_key: None,
            })
        }
    }
}

pub async fn unlock_remote_with_recovery_key(
    storage: &dyn RemoteStorage,
    recovery_code: &str,
) -> Result<RemoteRepoHandle, SyncError> {
    let repo_path = format!("{REPO_PREFIX}/repo.json");
    let raw = storage.read(&repo_path).await?;
    let metadata: RepoMetadata =
        serde_json::from_slice(&raw).map_err(|e| SyncError::Codec(e.to_string()))?;
    let rec = RecoveryKey::parse_grouped(recovery_code)?;
    let master = metadata.unlock_with_recovery_key(&rec)?;
    Ok(RemoteRepoHandle {
        metadata,
        codec: Arc::new(AeadCodec::new(master)),
        recovery_key: Some(rec),
    })
}

/// Commit DAG 多端同步协调器
pub struct SyncCoordinator {
    remote_id: String,
    vault: Arc<Vault>,
    storage: Arc<dyn RemoteStorage>,
    codec: Arc<dyn PayloadCodec>,
    device: DeviceIdentity,
}

impl SyncCoordinator {
    pub fn new(
        remote_id: impl Into<String>,
        vault: Arc<Vault>,
        storage: Arc<dyn RemoteStorage>,
        codec: Arc<dyn PayloadCodec>,
        device: DeviceIdentity,
    ) -> Self {
        Self {
            remote_id: remote_id.into(),
            vault,
            storage,
            codec,
            device,
        }
    }
}

fn sanitize_slug(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn parse_platform_source(s: &str) -> PlatformSource {
    match s {
        "steam" => PlatformSource::Steam,
        "epic" => PlatformSource::Epic,
        "gog" => PlatformSource::Gog,
        "managed_body" => PlatformSource::ManagedBody,
        _ => PlatformSource::Local,
    }
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}
