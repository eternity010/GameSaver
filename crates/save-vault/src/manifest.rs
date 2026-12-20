use crate::error::VaultError;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const MANIFEST_FORMAT_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SnapshotKind {
    Exit,
    Autosave,
    Manual,
    PreLaunch,
    PreRestore,
    CloudImport,
    ConflictMerge,
}

impl SnapshotKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Exit => "exit",
            Self::Autosave => "autosave",
            Self::Manual => "manual",
            Self::PreLaunch => "pre_launch",
            Self::PreRestore => "pre_restore",
            Self::CloudImport => "cloud_import",
            Self::ConflictMerge => "conflict_merge",
        }
    }

    pub fn from_db_str(s: &str) -> Self {
        match s {
            "exit" => Self::Exit,
            "autosave" => Self::Autosave,
            "manual" => Self::Manual,
            "pre_launch" => Self::PreLaunch,
            "pre_restore" => Self::PreRestore,
            "cloud_import" => Self::CloudImport,
            "conflict_merge" => Self::ConflictMerge,
            _ => Self::Manual,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SnapshotManifest {
    pub format_version: u32,
    pub game_id: String,
    pub parent_id: Option<String>,
    pub second_parent_id: Option<String>,
    pub branch_name: String,
    pub kind: SnapshotKind,
    pub device_id: String,
    pub created_at: i64,
    pub files: Vec<ManifestFileEntry>,
    pub registries: Vec<ManifestRegistryEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ManifestFileEntry {
    pub scope_id: String,
    pub scope_root_template: String,
    pub rel_path: String,
    pub size: u64,
    pub mtime_unix: i64,
    pub content_hash: String,
    pub storage: ObjectStorageRef,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ObjectStorageRef {
    WholeFile { object_hash: String },
    Chunked { chunk_list_hash: String, chunk_count: u32 },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ManifestRegistryEntry {
    pub scope_id: String,
    pub root_template: String,
    pub tree_hash: String,
    pub key_count: u32,
    pub value_count: u32,
}

impl SnapshotManifest {
    pub fn canonicalize(&mut self) {
        self.files.sort_by(|a, b| {
            a.scope_id
                .cmp(&b.scope_id)
                .then(a.rel_path.cmp(&b.rel_path))
        });
        self.registries.sort_by(|a, b| a.scope_id.cmp(&b.scope_id));
    }

    pub fn compute_snapshot_id(&self) -> Result<String, VaultError> {
        let bytes = postcard::to_stdvec(self)
            .map_err(|e| VaultError::Codec(format!("encode SnapshotManifest: {e}")))?;
        Ok(blake3::hash(&bytes).to_hex().to_string())
    }

    pub fn encode_compressed(&self) -> Result<Vec<u8>, VaultError> {
        let raw = postcard::to_stdvec(self)
            .map_err(|e| VaultError::Codec(format!("encode SnapshotManifest: {e}")))?;
        zstd::encode_all(raw.as_slice(), 3)
            .map_err(|e| VaultError::Codec(format!("zstd compress manifest: {e}")))
    }

    pub fn decode_compressed(blob: &[u8]) -> Result<Self, VaultError> {
        let raw = zstd::decode_all(blob)
            .map_err(|e| VaultError::Codec(format!("zstd decode manifest: {e}")))?;
        postcard::from_bytes(&raw)
            .map_err(|e| VaultError::Codec(format!("decode SnapshotManifest: {e}")))
    }

    /// 生成仅依赖实质内容（文件集合内容哈希 + 注册表树哈希）的指纹，用于跳过无变化提交
    pub fn content_fingerprint(&self) -> String {
        let mut hasher = blake3::Hasher::new();
        for f in &self.files {
            hasher.update(b"F\0");
            hasher.update(f.scope_id.as_bytes());
            hasher.update(b"\0");
            hasher.update(f.rel_path.as_bytes());
            hasher.update(b"\0");
            hasher.update(f.content_hash.as_bytes());
            hasher.update(b"\n");
        }
        for r in &self.registries {
            hasher.update(b"R\0");
            hasher.update(r.scope_id.as_bytes());
            hasher.update(b"\0");
            hasher.update(r.tree_hash.as_bytes());
            hasher.update(b"\n");
        }
        hasher.finalize().to_hex().to_string()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SnapshotDiff {
    pub added_files: Vec<String>,
    pub modified_files: Vec<String>,
    pub removed_files: Vec<String>,
    pub changed_registries: Vec<String>,
}

impl SnapshotDiff {
    pub fn is_empty(&self) -> bool {
        self.added_files.is_empty()
            && self.modified_files.is_empty()
            && self.removed_files.is_empty()
            && self.changed_registries.is_empty()
    }
}

pub fn compute_manifest_diff(
    base: Option<&SnapshotManifest>,
    target: &SnapshotManifest,
) -> SnapshotDiff {
    let base_files: BTreeMap<String, &str> = base
        .map(|m| {
            m.files
                .iter()
                .map(|f| (format!("{}:{}", f.scope_id, f.rel_path), f.content_hash.as_str()))
                .collect()
        })
        .unwrap_or_default();

    let target_files: BTreeMap<String, &str> = target
        .files
        .iter()
        .map(|f| (format!("{}:{}", f.scope_id, f.rel_path), f.content_hash.as_str()))
        .collect();

    let mut added_files = Vec::new();
    let mut modified_files = Vec::new();
    let mut removed_files = Vec::new();

    for (key, t_hash) in &target_files {
        match base_files.get(key) {
            None => added_files.push(key.clone()),
            Some(b_hash) if b_hash != t_hash => modified_files.push(key.clone()),
            _ => {}
        }
    }
    for key in base_files.keys() {
        if !target_files.contains_key(key) {
            removed_files.push(key.clone());
        }
    }

    let base_regs: BTreeMap<&str, &str> = base
        .map(|m| {
            m.registries
                .iter()
                .map(|r| (r.scope_id.as_str(), r.tree_hash.as_str()))
                .collect()
        })
        .unwrap_or_default();
    let target_regs: BTreeMap<&str, &str> = target
        .registries
        .iter()
        .map(|r| (r.scope_id.as_str(), r.tree_hash.as_str()))
        .collect();

    let all_reg_keys: BTreeSet<&str> = base_regs
        .keys()
        .copied()
        .chain(target_regs.keys().copied())
        .collect();
    let changed_registries = all_reg_keys
        .into_iter()
        .filter(|k| base_regs.get(k) != target_regs.get(k))
        .map(ToString::to_string)
        .collect();

    SnapshotDiff {
        added_files,
        modified_files,
        removed_files,
        changed_registries,
    }
}
