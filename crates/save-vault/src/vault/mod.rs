mod branch_sync;
mod devices;
mod library;
mod maintenance;
mod restore;
mod snapshot;
mod tyrano_compat;

use crate::cas::{CasObjectKind, CasStore, StoredObjectMeta};
use crate::error::VaultError;
use crate::manifest::{SnapshotDiff, SnapshotKind};
use crate::registry::{default_registry_backend, RegistryBackend};
use crate::schema::configure_and_migrate;
use gamesaver_rule_engine::{PathResolver, PlatformSource, RuleSource};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegisterGameRequest {
    pub game_id: String,
    pub display_name: String,
    pub install_root: PathBuf,
    pub executable_rel: PathBuf,
    pub platform_source: PlatformSource,
    pub platform_app_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct InstalledBodyMeta {
    pub version_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version_label: Option<String>,
    pub synced_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GameRecord {
    pub game_id: String,
    pub display_name: String,
    pub install_root: PathBuf,
    pub executable_rel: PathBuf,
    pub platform_source: String,
    pub platform_app_id: Option<String>,
    pub steam_id_override: Option<String>,
    pub active_branch: String,
    pub head_snapshot_id: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone)]
pub struct CommitSnapshotRequest {
    pub game_id: String,
    pub kind: SnapshotKind,
    pub device_id: String,
    pub note: Option<String>,
    pub skip_if_unchanged: bool,
    pub pinned: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotSummary {
    pub snapshot_id: String,
    pub game_id: String,
    pub parent_id: Option<String>,
    pub second_parent_id: Option<String>,
    pub branch_name: String,
    pub kind: SnapshotKind,
    pub device_id: String,
    pub note: Option<String>,
    pub file_count: u32,
    pub registry_count: u32,
    pub logical_bytes: u64,
    pub stored_bytes: u64,
    pub pinned: bool,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BranchInfo {
    pub game_id: String,
    pub branch_name: String,
    pub tip_snapshot_id: String,
    pub is_conflict: bool,
    pub is_active: bool,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceDiff {
    pub game_id: String,
    pub head_snapshot_id: Option<String>,
    pub has_changes: bool,
    pub diff: SnapshotDiff,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RestoreReport {
    pub game_id: String,
    pub pre_restore_snapshot_id: String,
    pub restored_snapshot_id: String,
    pub active_branch: String,
    pub files_written: usize,
    pub files_removed: usize,
    pub registries_restored: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RetentionPolicy {
    pub keep_versions_per_branch: usize,
    pub keep_autosaves_per_game: usize,
}

impl Default for RetentionPolicy {
    fn default() -> Self {
        Self {
            keep_versions_per_branch: 20,
            keep_autosaves_per_game: 2,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GcReport {
    pub pruned_snapshots: usize,
    pub removed_cas_objects: usize,
    pub reclaimed_bytes: u64,
}

#[derive(Debug, Clone)]
pub struct ConflictMergeRequest {
    pub game_id: String,
    pub branch_name: String,
    pub parent_id: String,
    pub second_parent_id: String,
    pub content_source_snapshot_id: String,
    pub device_id: String,
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncRemoteRecord {
    pub remote_id: String,
    pub name: String,
    pub driver: String,
    pub config_encrypted: Vec<u8>,
    pub e2e_enabled: bool,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncRefRecord {
    pub remote_id: String,
    pub remote_name: String,
    pub remote_driver: String,
    pub game_id: String,
    pub branch_name: String,
    pub remote_tip_id: Option<String>,
    pub last_synced_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuleSuggestionRecord {
    pub suggestion_id: String,
    pub game_id: String,
    pub session_id: String,
    pub proposed_yaml: String,
    pub summary_json: String,
    pub status: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScrubReport {
    pub checked_snapshots: usize,
    pub checked_objects: usize,
    pub corrupted_objects: Vec<String>,
    pub missing_objects: Vec<String>,
}

impl ScrubReport {
    pub fn is_healthy(&self) -> bool {
        self.corrupted_objects.is_empty() && self.missing_objects.is_empty()
    }
}

/// RAII 钉选句柄：在异步拉取/导入 CAS 对象期间钉住尚未被任何本地快照引用的对象哈希，
/// 防止并发 `prune_and_gc` 误删在途对象（无需跨 `.await` 持有锁）。
pub struct CasImportPin {
    registry: Arc<Mutex<HashMap<String, usize>>>,
    pinned: Vec<String>,
}

impl CasImportPin {
    pub fn pin_hash(&mut self, hash: impl Into<String>) {
        let h = hash.into();
        let mut guard = self.registry.lock().unwrap();
        *guard.entry(h.clone()).or_insert(0) += 1;
        self.pinned.push(h);
    }
}

impl Drop for CasImportPin {
    fn drop(&mut self) {
        if self.pinned.is_empty() {
            return;
        }
        let mut guard = self.registry.lock().unwrap();
        for h in self.pinned.drain(..) {
            if let Some(cnt) = guard.get_mut(&h) {
                if *cnt <= 1 {
                    guard.remove(&h);
                } else {
                    *cnt -= 1;
                }
            }
        }
    }
}

pub struct Vault {
    conn: Mutex<Connection>,
    vault_root: PathBuf,
    cas: CasStore,
    cas_gc_lock: RwLock<()>,
    inflight_cas_hashes: Arc<Mutex<HashMap<String, usize>>>,
    resolver: Arc<dyn PathResolver>,
    registry: Box<dyn RegistryBackend>,
}

impl Vault {
    pub fn open(vault_root: PathBuf, resolver: Arc<dyn PathResolver>) -> Result<Self, VaultError> {
        Self::open_with_registry(vault_root, resolver, default_registry_backend())
    }

    pub fn open_with_registry(
        vault_root: PathBuf,
        resolver: Arc<dyn PathResolver>,
        registry: Box<dyn RegistryBackend>,
    ) -> Result<Self, VaultError> {
        fs::create_dir_all(&vault_root)?;
        fs::create_dir_all(vault_root.join("staging"))?;
        let cas = CasStore::new(vault_root.join("objects"))?;
        let db_path = vault_root.join("vault.db");
        let mut conn = Connection::open(db_path)?;
        configure_and_migrate(&mut conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
            vault_root,
            cas,
            cas_gc_lock: RwLock::new(()),
            inflight_cas_hashes: Arc::new(Mutex::new(HashMap::new())),
            resolver,
            registry,
        })
    }

    pub fn vault_root(&self) -> &Path {
        &self.vault_root
    }

    pub fn cas(&self) -> &CasStore {
        &self.cas
    }

    pub fn begin_cas_import_pin(&self) -> CasImportPin {
        CasImportPin {
            registry: self.inflight_cas_hashes.clone(),
            pinned: Vec::new(),
        }
    }

    /// 在 CAS GC 读锁保护下钉选并写入远端校验过的对象，确保写入与并发 GC Sweep 互斥。
    pub fn put_cas_object_pinned(
        &self,
        pin: &mut CasImportPin,
        kind: CasObjectKind,
        expected_hash: &str,
        zstd_payload: &[u8],
    ) -> Result<StoredObjectMeta, VaultError> {
        let _gc_read = self.cas_gc_lock.read().unwrap();
        pin.pin_hash(expected_hash);
        self.cas
            .put_raw_compressed_verified(kind, expected_hash, zstd_payload)
    }
}

fn validate_branch_name(name: &str) -> Result<(), VaultError> {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed.len() > 64
        || trimmed.contains("..")
        || trimmed.starts_with('/')
        || trimmed.ends_with('/')
        || trimmed
            .chars()
            .any(|c| c.is_control() || matches!(c, '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
    {
        return Err(VaultError::InvalidBranchName(name.to_string()));
    }
    Ok(())
}

fn row_to_game(row: &rusqlite::Row<'_>) -> rusqlite::Result<GameRecord> {
    Ok(GameRecord {
        game_id: row.get(0)?,
        display_name: row.get(1)?,
        install_root: PathBuf::from(row.get::<_, String>(2)?),
        executable_rel: PathBuf::from(row.get::<_, String>(3)?),
        platform_source: row.get(4)?,
        platform_app_id: row.get(5)?,
        steam_id_override: row.get(6)?,
        active_branch: row.get(7)?,
        head_snapshot_id: row.get(8)?,
        created_at: row.get(9)?,
        updated_at: row.get(10)?,
    })
}

fn row_to_snapshot_summary(row: &rusqlite::Row<'_>) -> rusqlite::Result<SnapshotSummary> {
    let kind_str: String = row.get(5)?;
    Ok(SnapshotSummary {
        snapshot_id: row.get(0)?,
        game_id: row.get(1)?,
        parent_id: row.get(2)?,
        second_parent_id: row.get(3)?,
        branch_name: row.get(4)?,
        kind: SnapshotKind::from_db_str(&kind_str),
        device_id: row.get(6)?,
        note: row.get(7)?,
        file_count: row.get::<_, i64>(8)? as u32,
        registry_count: row.get::<_, i64>(9)? as u32,
        logical_bytes: row.get::<_, i64>(10)? as u64,
        stored_bytes: row.get::<_, i64>(11)? as u64,
        pinned: row.get::<_, i64>(12)? != 0,
        created_at: row.get(13)?,
    })
}

fn rule_source_str(source: RuleSource) -> &'static str {
    match source {
        RuleSource::Manifest => "manifest",
        RuleSource::EnginePlugin => "engine_plugin",
        RuleSource::EtwLearned => "etw_learned",
        RuleSource::UserManual => "user_manual",
    }
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}
