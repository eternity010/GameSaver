import { invoke } from "@tauri-apps/api/core";
import type {
  ActiveSessionView,
  AppSettings,
  BaiduOAuthToken,
  BodyTransferRecordView,
  BodyUpdateApplyRequest,
  BodyUpdateMode,
  BodyUpdatePreview,
  BodyUpdateReport,
  CaptureArmView,
  CapturedScreenFrame,
  CloudHydrateReport,
  ConflictComparisonView,
  ConflictResolutionChoice,
  ConflictResolutionResult,
  CoverAssetView,
  DaemonStatusView,
  DiscardTransferResult,
  GameListItem,
  GameRecord,
  GameWorkbenchBundle,
  ImportCatalogGameReport,
  LaunchOutcome,
  ManifestInfoView,
  PublishCatalogReport,
  RegisterGameInput,
  RemoteBodyManifest,
  RemoteCatalogItemView,
  RemoteConfigInput,
  RemoteHealthView,
  RestoreReport,
  RetentionPolicy,
  SaveRuleDocument,
  ScannedGamePreview,
  ScopeRule,
  SnapshotDetailView,
  SnapshotDiff,
  SnapshotSummary,
  StoreBodyCardView,
  StoreBodyInstallResult,
  SyncExecutionReport,
  SyncRemoteSummary,
  SyncStatusReport,
  UninstallManagedBodyReport,
  UnlockE2eResult,
  VerifyAndGcResult,
} from "./types";

// --- Library ---
export const libraryListGames = () => invoke<GameListItem[]>("library_list_games");
export const libraryScanDirectory = (dir: string) =>
  invoke<ScannedGamePreview[]>("library_scan_directory", { dir });
export const libraryProbeSingle = (target: string) =>
  invoke<ScannedGamePreview>("library_probe_single", { target });
export const libraryProbePaths = (paths: string[]) =>
  invoke<ScannedGamePreview[]>("library_probe_paths", { paths });
export const libraryRegisterGames = (items: RegisterGameInput[]) =>
  invoke<GameRecord[]>("library_register_games", { items });
export const libraryRenameGame = (gameId: string, displayName: string) =>
  invoke<GameRecord>("library_rename_game", { gameId, displayName });
export const libraryUpdateInstallRoot = (gameId: string, newRoot: string) =>
  invoke<void>("library_update_install_root", { gameId, newRoot });
export const libraryMigrateToManaged = (gameId: string) =>
  invoke<GameRecord>("library_migrate_to_managed", { gameId });
export const libraryUninstallManagedBody = (gameId: string) =>
  invoke<UninstallManagedBodyReport>("library_uninstall_managed_body", { gameId });
export const libraryOpenInstallDir = (gameId: string) =>
  invoke<string>("library_open_install_dir", { gameId });
export const libraryPreviewBodyUpdate = (
  gameId: string,
  sourcePath: string,
  modeOverride?: BodyUpdateMode | null,
) =>
  invoke<BodyUpdatePreview>("library_preview_body_update", {
    gameId,
    sourcePath,
    modeOverride: modeOverride ?? null,
  });
export const libraryApplyBodyUpdate = (gameId: string, request: BodyUpdateApplyRequest) =>
  invoke<BodyUpdateReport>("library_apply_body_update", { gameId, request });
export const libraryGetCover = (gameId: string) =>
  invoke<CoverAssetView | null>("library_get_cover", { gameId });
export const librarySetCoverFile = (gameId: string, filePath: string) =>
  invoke<CoverAssetView>("library_set_cover_file", { gameId, filePath });
export const librarySetCoverUrl = (gameId: string, imageUrl: string) =>
  invoke<CoverAssetView>("library_set_cover_url", { gameId, imageUrl });
export const librarySetCoverClipboard = (gameId: string) =>
  invoke<CoverAssetView>("library_set_cover_clipboard", { gameId });
export const librarySetCoverDataUrl = (gameId: string, dataUrl: string) =>
  invoke<CoverAssetView>("library_set_cover_data_url", { gameId, dataUrl });
export const libraryCaptureScreenFrame = (delayMs?: number) =>
  invoke<CapturedScreenFrame>("library_capture_screen_frame", {
    delayMs: delayMs ?? null,
  });
export const libraryArmCoverCapture = (gameId: string) =>
  invoke<CaptureArmView>("library_arm_cover_capture", { gameId });
export const libraryDiscardCoverCapture = (captureId: string) =>
  invoke<void>("library_discard_cover_capture", { captureId });
export const libraryClearCover = (gameId: string) =>
  invoke<CoverAssetView | null>("library_clear_cover", { gameId });

// --- Vault & Workbench ---
export const vaultGetWorkbench = (gameId: string) =>
  invoke<GameWorkbenchBundle>("vault_get_workbench", { gameId });
export const vaultCommitSnapshot = (
  gameId: string,
  opts?: { note?: string; pin?: boolean; force?: boolean },
) =>
  invoke<SnapshotSummary | null>("vault_commit_snapshot", {
    gameId,
    note: opts?.note ?? null,
    pin: opts?.pin ?? false,
    force: opts?.force ?? false,
  });
export const vaultListSnapshots = (gameId: string, branch?: string, limit = 100) =>
  invoke<SnapshotSummary[]>("vault_list_snapshots", {
    gameId,
    branch: branch ?? null,
    limit,
  });
export const vaultGetSnapshotDetail = (snapshotId: string) =>
  invoke<SnapshotDetailView>("vault_get_snapshot_detail", { snapshotId });
export const vaultDiffSnapshots = (fromId: string, toId: string) =>
  invoke<SnapshotDiff>("vault_diff_snapshots", { fromId, toId });
export const vaultCreateBranch = (gameId: string, name: string, fromSnapshotId?: string) =>
  invoke<void>("vault_create_branch", {
    gameId,
    name,
    fromSnapshotId: fromSnapshotId ?? null,
  });
export const vaultSwitchBranch = (gameId: string, targetBranch: string) =>
  invoke<RestoreReport>("vault_switch_branch", { gameId, targetBranch });
export const vaultRestoreSnapshot = (gameId: string, snapshotId: string) =>
  invoke<RestoreReport>("vault_restore_snapshot", { gameId, snapshotId });
export const vaultApplyRule = (gameId: string, ruleYaml: string, suggestionId?: string) =>
  invoke<string>("vault_apply_rule", {
    gameId,
    ruleYaml,
    suggestionId: suggestionId ?? null,
  });
export const vaultSaveManualRule = (gameId: string, scopes: ScopeRule[]) =>
  invoke<SaveRuleDocument>("vault_save_manual_rule", { gameId, scopes });
export const vaultDismissSuggestion = (suggestionId: string) =>
  invoke<void>("vault_dismiss_suggestion", { suggestionId });
export const vaultExportLudusaviYaml = (gameId: string) =>
  invoke<string>("vault_export_ludusavi_yaml", { gameId });
export const vaultSetSteamIdOverride = (gameId: string, steamId: string | null) =>
  invoke<void>("vault_set_steam_id_override", { gameId, steamId });
export const vaultVerifyAndGc = (
  runGc: boolean,
  gameId?: string,
  policy?: RetentionPolicy,
) =>
  invoke<VerifyAndGcResult>("vault_verify_and_gc", {
    gameId: gameId ?? null,
    runGc,
    policy: policy ?? null,
  });

// --- Session ---
export const sessionLaunchGame = (gameId: string, bypassConflictCheck = false) =>
  invoke<LaunchOutcome>("session_launch_game", { gameId, bypassConflictCheck });
export const sessionListActive = () => invoke<ActiveSessionView[]>("session_list_active");
export const sessionForceStop = (gameId: string) =>
  invoke<boolean>("session_force_stop", { gameId });

// --- Sync ---
export const syncListRemotes = () => invoke<SyncRemoteSummary[]>("sync_list_remotes");
export const syncSaveRemote = (input: RemoteConfigInput) =>
  invoke<SyncRemoteSummary>("sync_save_remote", { input });
export const syncDeleteRemote = (remoteId: string) =>
  invoke<void>("sync_delete_remote", { remoteId });
export const syncTestRemote = (remoteId: string) =>
  invoke<RemoteHealthView>("sync_test_remote", { remoteId });
export const syncResetRemoteRepo = (remoteId: string) =>
  invoke<void>("sync_reset_remote_repo", { remoteId });
export const syncBaiduOAuthAuthorize = (
  appKey: string,
  secretKey: string,
  redirectUri?: string,
) =>
  invoke<BaiduOAuthToken>("sync_baidu_oauth_authorize", {
    appKey,
    secretKey,
    redirectUri: redirectUri ?? null,
  });
export const syncBaiduOAuthExchangeCode = (
  appKey: string,
  secretKey: string,
  code: string,
  redirectUri?: string,
) =>
  invoke<BaiduOAuthToken>("sync_baidu_oauth_exchange_code", {
    appKey,
    secretKey,
    code,
    redirectUri: redirectUri ?? null,
  });
export const syncUnlockE2e = (remoteId: string, passphrase: string) =>
  invoke<UnlockE2eResult>("sync_unlock_e2e", { remoteId, passphrase });
export const syncInspectGame = (remoteId: string, gameId: string, branch: string) =>
  invoke<SyncStatusReport>("sync_inspect_game", { remoteId, gameId, branch });
export const syncRunGame = (remoteId: string, gameId: string, branch: string) =>
  invoke<SyncExecutionReport>("sync_run_game", { remoteId, gameId, branch });
export const syncPublishCatalog = (remoteId: string) =>
  invoke<PublishCatalogReport>("sync_publish_catalog", { remoteId });
export const syncListRemoteCatalog = (remoteId: string) =>
  invoke<RemoteCatalogItemView[]>("sync_list_remote_catalog", { remoteId });
export const syncBindRemoteGame = (
  remoteId: string,
  remoteGameId: string,
  opts?: { localTargetPath?: string | null; applyRule?: boolean; restoreSaves?: boolean },
) =>
  invoke<ImportCatalogGameReport>("sync_bind_remote_game", {
    remoteId,
    remoteGameId,
    localTargetPath: opts?.localTargetPath ?? null,
    applyRule: opts?.applyRule ?? true,
    restoreSaves: opts?.restoreSaves ?? true,
  });
export const syncHydrateCloudLibrary = (remoteId: string, forceRefreshBodies = false) =>
  invoke<CloudHydrateReport>("sync_hydrate_cloud_library", {
    remoteId,
    forceRefreshBodies,
  });
export const syncGetConflictComparison = (
  remoteId: string,
  gameId: string,
  localBranch: string,
  conflictBranch: string,
) =>
  invoke<ConflictComparisonView>("sync_get_conflict_comparison", {
    remoteId,
    gameId,
    localBranch,
    conflictBranch,
  });
export const syncResolveConflict = (
  remoteId: string,
  gameId: string,
  localBranch: string,
  conflictBranch: string,
  choice: ConflictResolutionChoice,
) =>
  invoke<ConflictResolutionResult>("sync_resolve_conflict", {
    remoteId,
    gameId,
    localBranch,
    conflictBranch,
    choice,
  });

// --- Daemon & Settings ---
export const daemonGetStatus = () => invoke<DaemonStatusView>("daemon_get_status");
export const daemonReconnect = () => invoke<DaemonStatusView>("daemon_reconnect");
export const settingsGet = () => invoke<[AppSettings, ManifestInfoView]>("settings_get");
export const settingsUpdate = (settings: AppSettings) =>
  invoke<AppSettings>("settings_update", { settings });

// --- Optional Body Archive Extension ---
export const bodyExtPackageGame = (
  remoteId: string,
  gameId: string,
  versionLabel?: string | null,
) =>
  invoke<RemoteBodyManifest>("body_ext_package_game", {
    remoteId,
    gameId,
    versionLabel: versionLabel?.trim() || null,
  });
export const bodyExtListRemote = (remoteId: string, gameId: string) =>
  invoke<RemoteBodyManifest[]>("body_ext_list_remote", { remoteId, gameId });
export const bodyExtGetCachedStore = (remoteId: string) =>
  invoke<StoreBodyCardView[]>("body_ext_get_cached_store", { remoteId });
export const bodyExtListStore = (remoteId: string, forceRefresh = false) =>
  invoke<StoreBodyCardView[]>("body_ext_list_store", { remoteId, forceRefresh });
export const bodyExtDeleteVersion = (remoteId: string, gameId: string, versionId: string) =>
  invoke<void>("body_ext_delete_version", { remoteId, gameId, versionId });
export const bodyExtInstall = (
  remoteId: string,
  gameId: string,
  versionId: string,
  targetDir?: string | null,
) =>
  invoke<StoreBodyInstallResult>("body_ext_install", {
    remoteId,
    gameId,
    versionId,
    targetDir: targetDir ?? null,
  });
export const bodyExtListTransfers = () =>
  invoke<BodyTransferRecordView[]>("body_ext_list_transfers");
export const bodyExtCancelTransfer = (transferId: string) =>
  invoke<BodyTransferRecordView>("body_ext_cancel_transfer", { transferId });
export const bodyExtRetryTransfer = (transferId: string) =>
  invoke<BodyTransferRecordView>("body_ext_retry_transfer", { transferId });
export const bodyExtDiscardTransfer = (transferId: string) =>
  invoke<DiscardTransferResult>("body_ext_discard_transfer", { transferId });
