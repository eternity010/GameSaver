use crate::state::StoredRemoteConfig;
use gamesaver_rule_engine::{PlatformSource, RecognitionOutcome, SaveRuleDocument};
use gamesaver_save_vault::{
    BranchInfo, GameRecord, GcReport, RuleSuggestionRecord, ScrubReport, SnapshotSummary,
    WorkspaceDiff,
};
use serde::{Deserialize, Serialize};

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
    pub pending_suggestion_count: usize,
    pub has_conflict_branch: bool,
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
    pub active_rule: Option<SaveRuleDocument>,
    pub pending_suggestions: Vec<RuleSuggestionRecord>,
    pub branches: Vec<BranchInfo>,
    pub snapshots: Vec<SnapshotSummary>,
    pub workspace_diff: Option<WorkspaceDiff>,
    pub sync_refs: Vec<BranchSyncSummary>,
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

pub(crate) fn derive_slug(name: &str) -> String {
    let raw: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' })
        .collect();
    let parts: Vec<&str> = raw.split('-').filter(|s| !s.is_empty()).collect();
    if parts.is_empty() {
        format!("game-{}", &uuid::Uuid::new_v4().to_string()[..8])
    } else {
        parts.join("-")
    }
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
