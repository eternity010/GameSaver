use crate::state::StoredRemoteConfig;
use gamesaver_rule_engine::{IdentityBasis, PlatformSource, RecognitionOutcome, SaveRuleDocument};
use gamesaver_save_vault::{
    BranchInfo, GameRecord, GcReport, InstalledBodyMeta, RuleSuggestionRecord, ScrubReport,
    SnapshotKind, SnapshotSummary, WorkspaceDiff,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GameListItem {
    pub game_id: String,
    pub display_name: String,
    pub install_root: String,
    pub executable_rel: String,
    pub platform_source: String,
    pub platform_app_id: Option<String>,
    pub active_branch: String,
    pub head_snapshot_id: Option<String>,
    pub has_active_rule: bool,
    pub local_body_present: bool,
    pub pending_suggestion_count: usize,
    pub has_conflict_branch: bool,
    pub created_at: i64,
    pub last_activity_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScannedGamePreview {
    pub suggested_game_id: String,
    pub display_name: String,
    pub install_root: String,
    pub executable_rel: String,
    pub platform_source: PlatformSource,
    pub platform_app_id: Option<String>,
    pub identity_basis: IdentityBasis,
    pub identity_detail: String,
    pub recognition: RecognitionOutcome,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegisterGameInput {
    pub game_id: String,
    pub display_name: String,
    pub install_root: String,
    pub executable_rel: String,
    pub platform_source: PlatformSource,
    pub platform_app_id: Option<String>,
    pub initial_rule: Option<SaveRuleDocument>,
    #[serde(default)]
    pub import_to_managed_library: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BranchSyncSummary {
    pub remote_id: String,
    pub remote_name: String,
    pub remote_driver: String,
    pub remote_tip_id: Option<String>,
    pub last_synced_at: i64,
    pub in_sync_with_head: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GameWorkbenchBundle {
    pub game: GameRecord,
    pub local_body_present: bool,
    pub installed_body_meta: Option<InstalledBodyMeta>,
    pub active_rule: Option<SaveRuleDocument>,
    pub pending_suggestions: Vec<RuleSuggestionRecord>,
    pub branches: Vec<BranchInfo>,
    pub snapshots: Vec<SnapshotSummary>,
    pub workspace_diff: Option<WorkspaceDiff>,
    pub sync_refs: Vec<BranchSyncSummary>,
    #[serde(default)]
    pub device_names: HashMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotFileItemView {
    pub scope_id: String,
    pub scope_root_template: String,
    pub resolved_root: Option<String>,
    pub rel_path: String,
    pub size: u64,
    pub mtime_unix: i64,
    pub content_hash: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotRegistryItemView {
    pub scope_id: String,
    pub root_template: String,
    pub key_count: u32,
    pub value_count: u32,
    pub tree_hash: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotDetailView {
    pub snapshot_id: String,
    pub game_id: String,
    pub branch_name: String,
    pub kind: SnapshotKind,
    pub device_id: String,
    pub created_at: i64,
    pub parent_id: Option<String>,
    pub total_logical_bytes: u64,
    pub files: Vec<SnapshotFileItemView>,
    pub registries: Vec<SnapshotRegistryItemView>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifyAndGcResult {
    pub gc: Option<GcReport>,
    pub scrub: ScrubReport,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncRemoteSummary {
    pub remote_id: String,
    pub name: String,
    pub driver: String,
    pub e2e_enabled: bool,
    pub e2e_unlocked: bool,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteConfigInput {
    pub remote_id: Option<String>,
    pub name: String,
    pub driver: String,
    pub config: StoredRemoteConfig,
    pub e2e_enabled: bool,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnlockE2eResult {
    pub unlocked: bool,
    pub recovery_key: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManifestInfoView {
    pub entry_count: usize,
    pub etag: Option<String>,
    pub compiled_at: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteHealthView {
    pub reachable: bool,
    pub repo_initialized: bool,
    pub repo_e2e_enabled: Option<bool>,
    pub mode_mismatch: bool,
    pub entry_count: usize,
    pub message: String,
}
