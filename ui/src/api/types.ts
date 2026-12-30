export interface AppErrorPayload {
  code: string;
  message: string;
  recoverable: boolean;
  detail?: string;
}

export type PlatformSource = "local" | "steam" | "epic" | "gog" | "managed_body";
export type RuleSource = "manifest" | "engine_plugin" | "etw_learned" | "user_manual";
export type FileScopePolicy = "explicit_files" | "include_globs" | "whole_subtree";
export type SnapshotKind =
  | "exit"
  | "autosave"
  | "manual"
  | "pre_launch"
  | "pre_restore"
  | "cloud_import"
  | "conflict_merge";

export interface FileScopeRule {
  kind: "file";
  id: string;
  root: string;
  policy: FileScopePolicy;
  include?: string[];
  exclude?: string[];
  max_file_bytes?: number;
  max_file_count?: number;
}

export interface RegistryScopeRule {
  kind: "registry";
  id: string;
  root: string;
  include_values?: string[];
  exclude_values?: string[];
  exclude_subkeys?: string[];
}

export type ScopeRule = FileScopeRule | RegistryScopeRule;

export interface SaveRuleDocument {
  schema_version: number;
  game_id: string;
  source: RuleSource;
  confidence: number;
  steam_id_format?: "steam3" | "steam64" | "hex" | null;
  scopes: ScopeRule[];
  notes?: string[];
}

export interface RecognitionOutcome {
  tier: "l0_manifest" | "l1_engine_plugin" | "unresolved";
  confidence: number;
  direct_activate: boolean;
  rule: SaveRuleDocument | null;
  candidates_for_etw: string[];
  explanations: string[];
}

export interface GameListItem {
  gameId: string;
  displayName: string;
  installRoot: string;
  executableRel: string;
  platformSource: string;
  platformAppId: string | null;
  activeBranch: string;
  headSnapshotId: string | null;
  hasActiveRule: boolean;
  localBodyPresent?: boolean;
  pendingSuggestionCount: number;
  hasConflictBranch: boolean;
  createdAt?: number;
  lastActivityAt?: number;
  updatedAt: number;
}

export interface CoverAssetView {
  dataUrl: string;
  source: "custom" | "steam_cache" | "game_dir";
}

export interface CapturedScreenFrame {
  dataUrl: string;
  width: number;
  height: number;
}

export interface CaptureArmView {
  captureId: string;
  shortcut: string;
}

export interface GameRecord {
  game_id: string;
  display_name: string;
  install_root: string;
  executable_rel: string;
  platform_source: string;
  platform_app_id: string | null;
  steam_id_override: string | null;
  active_branch: string;
  head_snapshot_id: string | null;
  created_at: number;
  updated_at: number;
}

export type IdentityBasis =
  | "steam_app_id"
  | "gog_app_id"
  | "epic_app_id"
  | "dlsite_work_code"
  | "unity_product"
  | "rpgm_system"
  | "renpy_options"
  | "godot_config"
  | "package_json_name"
  | "pe_product_info"
  | "normalized_title";

export interface ScannedGamePreview {
  suggestedGameId: string;
  displayName: string;
  installRoot: string;
  executableRel: string;
  platformSource: PlatformSource;
  platformAppId: string | null;
  identityBasis: IdentityBasis;
  identityDetail: string;
  recognition: RecognitionOutcome;
}

export interface RegisterGameInput {
  gameId: string;
  displayName: string;
  installRoot: string;
  executableRel: string;
  platformSource: PlatformSource;
  platformAppId: string | null;
  initialRule: SaveRuleDocument | null;
  importToManagedLibrary?: boolean;
}

export interface UninstallManagedBodyReport {
  gameId: string;
  removedDir: string;
  reclaimedBytes: number;
  safetySnapshotId: string | null;
}

export interface RuleSuggestionRecord {
  suggestion_id: string;
  game_id: string;
  session_id: string;
  proposed_yaml: string;
  summary_json: string;
  status: string;
  created_at: number;
}

export interface BranchInfo {
  game_id: string;
  branch_name: string;
  tip_snapshot_id: string;
  is_conflict: boolean;
  is_active: boolean;
  updated_at: number;
}

export interface SnapshotSummary {
  snapshot_id: string;
  game_id: string;
  parent_id: string | null;
  second_parent_id: string | null;
  branch_name: string;
  kind: SnapshotKind;
  device_id: string;
  note: string | null;
  file_count: number;
  registry_count: number;
  logical_bytes: number;
  stored_bytes: number;
  pinned: boolean;
  created_at: number;
}

export interface SnapshotDiff {
  added_files: string[];
  modified_files: string[];
  removed_files: string[];
  changed_registries: string[];
}

export interface SnapshotFileItemView {
  scopeId: string;
  scopeRootTemplate: string;
  resolvedRoot: string | null;
  relPath: string;
  size: number;
  mtimeUnix: number;
  contentHash: string;
}

export interface SnapshotRegistryItemView {
  scopeId: string;
  rootTemplate: string;
  keyCount: number;
  valueCount: number;
  treeHash: string;
}

export interface SnapshotDetailView {
  snapshotId: string;
  gameId: string;
  branchName: string;
  kind: SnapshotKind;
  deviceId: string;
  createdAt: number;
  parentId: string | null;
  totalLogicalBytes: number;
  files: SnapshotFileItemView[];
  registries: SnapshotRegistryItemView[];
}

export interface WorkspaceDiff {
  game_id: string;
  head_snapshot_id: string | null;
  has_changes: boolean;
  diff: SnapshotDiff;
}

export interface BranchSyncSummary {
  remoteId: string;
  remoteName: string;
  remoteDriver: string;
  remoteTipId: string | null;
  lastSyncedAt: number;
  inSyncWithHead: boolean;
}

export interface InstalledBodyMeta {
  versionId: string;
  versionLabel?: string | null;
  syncedAt: number;
}

export interface GameWorkbenchBundle {
  game: GameRecord;
  localBodyPresent?: boolean;
  installedBodyMeta?: InstalledBodyMeta | null;
  activeRule: SaveRuleDocument | null;
  pendingSuggestions: RuleSuggestionRecord[];
  branches: BranchInfo[];
  snapshots: SnapshotSummary[];
  workspaceDiff: WorkspaceDiff | null;
  syncRefs: BranchSyncSummary[];
  deviceNames?: Record<string, string>;
}

export interface RestoreReport {
  game_id: string;
  pre_restore_snapshot_id: string;
  restored_snapshot_id: string;
  active_branch: string;
  files_written: number;
  files_removed: number;
  registries_restored: number;
}

export interface RetentionPolicy {
  keep_versions_per_branch: number;
  keep_autosaves_per_game: number;
}

export interface GcReport {
  pruned_snapshots: number;
  removed_cas_objects: number;
  reclaimed_bytes: number;
}

export interface ScrubReport {
  checked_snapshots: number;
  checked_objects: number;
  corrupted_objects: string[];
  missing_objects: string[];
}

export interface VerifyAndGcResult {
  gc: GcReport | null;
  scrub: ScrubReport;
}

export interface ActiveSessionView {
  session_id: string;
  game_id: string;
  root_pid: number;
  mode: "GuardAndAdapt" | "FullLearning";
  started_at_ms: number;
  last_autosave_at_ms: number | null;
  autosave_count: number;
}

export interface PreLaunchSyncSummary {
  status: "skipped" | "up_to_date" | "local_ahead" | "pulled" | "conflict" | "offline_skipped" | string;
  remoteName?: string | null;
  fromDevice?: string | null;
  message?: string | null;
}

export type LaunchOutcome =
  | {
      kind: "started";
      sessionId: string;
      pid: number;
      preLaunchSnapshot: string | null;
      preLaunchSync?: PreLaunchSyncSummary | null;
    }
  | {
      kind: "blocked_by_cloud_conflict";
      gameId: string;
      conflictBranches: string[];
    };

export interface SyncRemoteSummary {
  remoteId: string;
  name: string;
  driver: string;
  e2eEnabled: boolean;
  e2eUnlocked: boolean;
  enabled: boolean;
}

export interface RemoteConfigInput {
  remoteId?: string;
  name: string;
  driver: string;
  config: Record<string, unknown>;
  e2eEnabled: boolean;
  enabled: boolean;
}

export interface UnlockE2eResult {
  unlocked: boolean;
  recoveryKey: string | null;
}

export interface BaiduOAuthToken {
  accessToken: string;
  refreshToken: string | null;
  expiresIn: number | null;
  expiresAtUnix: number | null;
}

export interface RemoteHealthView {
  reachable: boolean;
  repoInitialized: boolean;
  repoE2eEnabled: boolean | null;
  modeMismatch: boolean;
  entryCount: number;
  message: string;
}

export type DagRelation =
  | "UpToDate"
  | { Ahead: { missing_remote_snapshots: string[] } }
  | { Behind: { target_tip: string; from_device: string } }
  | {
      Diverged: {
        local_tip: string;
        remote_tips: Array<{ device_name: string; tip_snapshot_id: string }>;
        common_ancestor: string | null;
      };
    };

export type SyncExecutionOutcome =
  | "UpToDate"
  | {
      Pushed: {
        tip_snapshot_id: string;
        uploaded_packs: number;
        uploaded_objects: number;
        uploaded_manifests: number;
      };
    }
  | {
      PulledFastForward: {
        tip_snapshot_id: string;
        downloaded_objects: number;
        workspace_updated: boolean;
      };
    }
  | {
      ConflictPreserved: {
        local_tip: string;
        conflict_branches: string[];
      };
    };

export interface SyncStatusReport {
  game_id: string;
  branch_name: string;
  local_tip: string | null;
  relation: DagRelation;
  device_names?: Record<string, string>;
}

export interface SyncExecutionReport {
  game_id: string;
  branch_name: string;
  outcome: SyncExecutionOutcome;
}

export interface PublishCatalogReport {
  remoteId: string;
  publishedGames: number;
}

export interface RemoteCatalogItemView {
  gameId: string;
  displayName: string;
  executableRel: string;
  platformSource: string;
  platformAppId: string | null;
  activeBranch: string;
  hasRule: boolean;
  ruleSource: string | null;
  fromDeviceName: string;
  updatedAt: number;
  localMatchedGameId: string | null;
  localHasRule: boolean;
}

export interface ImportCatalogGameReport {
  gameId: string;
  registeredNew: boolean;
  ruleApplied: boolean;
  savesRestored: boolean;
  syncOutcome: SyncExecutionOutcome | null;
}

export interface CloudHydrateReport {
  remoteId: string;
  totalCloudGames: number;
  newlyRegistered: number;
  steamAutoMatched: number;
  rulesImported: number;
  coversQueued: number;
  bodyGamesCount: number;
  totalCloudBodyBytes: number;
  storeCards: StoreBodyCardView[];
}

export interface ConflictComparisonView {
  game_id: string;
  local_branch: string;
  conflict_branch: string;
  common_ancestor_id: string | null;
  local_tip_id: string;
  remote_tip_id: string;
  local_device_id: string;
  remote_device_id: string;
  local_updated_at: number;
  remote_updated_at: number;
  local_diff_from_base: SnapshotDiff;
  remote_diff_from_base: SnapshotDiff;
}

export type ConflictResolutionChoice =
  | "KeepLocalAndSupersede"
  | "AdoptRemoteAndSupersede"
  | { SplitIntoIndependentBranch: { new_branch_name: string } };

export interface ConflictResolutionResult {
  choice: ConflictResolutionChoice;
  merged_snapshot_id: string | null;
  restore_report: RestoreReport | null;
}

export interface DaemonStatusView {
  status: "connected" | "disconnected" | "reconnecting" | "service_missing";
  version: string | null;
  rssBytes: number;
  ioProvidersActive: boolean;
  verifiedUserSid: string | null;
}

export interface AppSettings {
  hotSnapshotEnabled: boolean;
  hotSnapshotCooldownSec: number;
  autoSyncOnExit: boolean;
  autoSyncBeforeLaunch: boolean;
  retentionPolicy: RetentionPolicy;
  bodyArchiveExtensionEnabled: boolean;
  managedLibraryRoot: string | null;
  customEnginePluginsDir: string | null;
  deviceId: string;
  deviceName: string;
}

export interface ManifestInfoView {
  entryCount: number;
  etag: string | null;
  compiledAt: number;
}

export interface RemoteBodyManifest {
  format_version: number;
  game_id: string;
  version_id: string;
  version_label?: string | null;
  display_name: string;
  executable_rel: string;
  file_count: number;
  total_raw_bytes: number;
  archive_bytes: number;
  archive_blake3: string;
  excluded_patterns: string[];
  created_at: number;
}

export interface BodyInstallReport {
  game_id: string;
  version_id: string;
  install_dir: string;
  extracted_files: number;
  executable_rel: string;
}

export interface StoreBodyCardView {
  gameId: string;
  displayName: string;
  executableRel: string;
  latestVersionId: string;
  latestArchiveBytes: number;
  latestTotalRawBytes: number;
  latestFileCount: number;
  latestCreatedAt: number;
  versionCount: number;
  versions: RemoteBodyManifest[];
  inLocalLibrary: boolean;
  localBodyPresent: boolean;
  localInstallRoot: string | null;
  cover: CoverAssetView | null;
}

export interface StoreBodyInstallResult {
  install: BodyInstallReport;
  registeredInLibrary: boolean;
  ruleImported: boolean;
  savesRestored: boolean;
  safetySnapshotId: string | null;
}

export interface BodyTransferRecordView {
  transferId: string;
  gameId: string;
  gameName: string;
  remoteId: string;
  kind: "body_upload" | "body_install";
  direction: "push" | "pull";
  status: "running" | "done" | "error" | "cancelled" | "interrupted";
  phase: string;
  stage: string;
  percent: number;
  doneBytes: number;
  totalBytes: number;
  speedBytesPerSec: number;
  doneFiles: number;
  totalFiles: number;
  versionId: string | null;
  archiveReady: boolean;
  stagingBytes: number;
  uploadedParts: number;
  totalParts: number;
  errorMessage: string | null;
  canCancel: boolean;
  canRetry: boolean;
  canDiscard: boolean;
  createdAt: number;
  updatedAt: number;
}

export interface DiscardTransferResult {
  transferId: string;
  reclaimedBytes: number;
}

export type BodyUpdateMode = "full_replace" | "overlay_patch";

export interface BodyUpdatePreview {
  gameId: string;
  sourceInput: string;
  resolvedSourceDir: string;
  unwrappedNestedDir: boolean;
  recommendedMode: BodyUpdateMode;
  selectedMode: BodyUpdateMode;
  targetDir: string;
  localBodyPresent: boolean;
  currentExecutableRel: string;
  detectedExecutableRel: string | null;
  executableChanged: boolean;
  identityWarning: string | null;
  patchAlignmentWarning: string | null;
  sourceFileCount: number;
  sourceTotalBytes: number;
  skippedSaveFiles: number;
  overwriteFileCount: number;
  addedFileCount: number;
  newPortableSaveScopes: string[];
  requiredDiskBytes: number;
  diskSpaceOk: boolean;
  diskSpaceError: string | null;
  canApply: boolean;
  blockingReason: string | null;
}

export interface BodyUpdateApplyRequest {
  sourcePath: string;
  mode: BodyUpdateMode;
  executableRelOverride?: string | null;
  newDisplayName?: string | null;
  confirmIdentityMismatch?: boolean;
}

export interface BodyUpdateReport {
  gameId: string;
  mode: BodyUpdateMode;
  targetDir: string;
  executableRel: string;
  displayName: string;
  copiedFiles: number;
  overwrittenFiles: number;
  addedFiles: number;
  skippedSaveFiles: number;
  totalBytesWritten: number;
  safetySnapshotId: string | null;
  savesRestored: boolean;
  mergedPortableScopes: string[];
}

export interface BodyUpdateProgressEvent {
  gameId: string;
  phase: string;
  stage: string;
  doneFiles: number;
  totalFiles: number;
  doneBytes: number;
  totalBytes: number;
  percent: number;
}
