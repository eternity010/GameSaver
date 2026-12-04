import { invoke } from "@tauri-apps/api/core";
import { confirm } from "@tauri-apps/plugin-dialog";
import type { CoverCrop, CoverPosition, Game, GameBodyVersion, GameCover, GameDetailView, GameRuntime, LaunchPrecheck, SaveLearningResult, SaveLearningSession, SaveProfile, SaveScope, SaveVersion } from "./domain/game";

export interface FrontendErrorReport {
  source: string;
  message: string;
  stack?: string;
  url?: string;
  line?: number;
  column?: number;
}

function errorMessage(reason: unknown): string {
  if (reason instanceof Error) return reason.message;
  if (typeof reason === "string") return reason;
  try {
    return JSON.stringify(reason);
  } catch {
    return String(reason);
  }
}

export function reportFrontendError(report: FrontendErrorReport): Promise<void> {
  return invoke<void>("report_frontend_error", { error: report });
}

/**
 * 危险操作的统一确认框：**必须 `await`**，一律不要再写 `window.confirm`。
 *
 * Tauri 的 dialog 插件在初始化时把 `window.confirm` 换成了一个 async 函数
 * （见 `tauri-plugin-dialog` 的 init 脚本）：
 *
 *     window.confirm = async function (message) {
 *       return await invoke("plugin:dialog|confirm", { message });
 *     };
 *
 * 而该插件 2.7.x **只注册了 open / save / message 三个命令，没有 `confirm`** —— 这个调用
 * 必然被运行期拒绝（日志里长这样：`Command plugin:dialog|confirm not allowed by ACL`），
 * 却仍然**返回一个 Promise**。于是 `if (!window.confirm(...)) return` 这种同步写法全部静默
 * 失效：`!Promise` 恒为 false，那个 `return` 一次都不会执行 —— 彻底删除、有游戏在运行时退出、
 * 删除云端版本这类不可逆操作会**不问用户、直接执行**。
 *
 * 这里统一改走 `@tauri-apps/plugin-dialog` 的 `confirm()`，它内部调用的是已授权的
 * `plugin:dialog|message`（`dialog:default` 里就有）。三点约定：
 *
 * 1. 必须 `await` —— 漏掉就退回上面那个陷阱，`cargo test --lib` 有守卫测试扫描前端源码，
 *    禁止再出现 `window.confirm`；
 * 2. 出错时**按取消处理**（fail-closed）：宁可少做一次危险动作，也不能不问就做；
 * 3. `=== true` 是刻意的收紧：任何非 `true`（含异常对象、undefined）都当作用户没同意。
 */
export async function confirmAction(message: string, title?: string): Promise<boolean> {
  try {
    return (await confirm(message, title)) === true;
  } catch (reason) {
    console.error("确认框不可用，已按取消处理（本次操作不会执行）", reason);
    return false;
  }
}

function invokeCommand<T>(command: string, args?: Record<string, unknown>): Promise<T> {
  return invoke<T>(command, args).catch((reason) => {
    void reportFrontendError({
      source: "tauri_command",
      message: `${command}: ${errorMessage(reason)}`,
      stack: reason instanceof Error ? reason.stack : undefined,
    }).catch(() => undefined);
    throw reason;
  });
}

/**
 * 任务分类，由后端给出。
 *
 * 前端所有「这个任务要不要显示、能不能取消、算不算进角标」的判断都从这里派生。
 * 此前这些判断是两份逐字重复的硬编码白名单（`App.vue` 一份、`TransferCenter.vue`
 * 一份），只覆盖 6/20 个任务类型，`restore_save_version`、`launch_game` 这类任务
 * 因此离开详情页就既看不到也取消不了。
 */
export type TaskCategory =
  | "body_transfer"
  | "cloud_save_sync"
  | "save_restore"
  | "session"
  | "maintenance";

export interface AppTask {
  taskId: string;
  taskType: string;
  /** 旧数据可能缺这个字段，`taskCategoryOf()` 会兜底。 */
  category?: TaskCategory;
  cancellable?: boolean;
  status: "pending" | "running" | "success" | "failed" | "cancelled" | "interrupted";
  progress: number;
  message: string;
  gameUid?: string;
  createdAt?: string;
  error?: string;
  /**
   * 任务产物。**只有 `getTask()` 会返回它**：`listTasks()` 返回的是列表视图，刻意不含
   * `result`（它没有体积上限，实测占了整份任务列表 99.5% 的体积）。需要它就单独取。
   */
  result?: unknown;
  retry?: TaskRetry;
}

export interface TaskRetry {
  operation: string;
  gameUid: string;
  gameKey?: string;
  versionId?: string;
  remotePath?: string;
  remoteFsId?: number;
}

export interface BaiduStatus {
  authorized: boolean;
  tokenPath?: string;
  expiresAt?: number;
  expired: boolean;
  refreshError?: string;
  reauthorizationRequired?: boolean;
}

export interface ElevationStatus {
  isAdmin: boolean;
  canRestartAsAdmin: boolean;
}

export function getElevationStatus(): Promise<ElevationStatus> {
  return invokeCommand<ElevationStatus>("get_elevation_status");
}

export function restartAsAdmin(): Promise<void> {
  return invokeCommand<void>("restart_as_admin");
}

export interface BaiduConfigView {
  configured: boolean;
  appKey?: string;
  secretKeyConfigured: boolean;
  autoUploadBody: boolean;
  autoSyncSave: boolean;
  checkCloudSaveOnLaunch: boolean;
  cloudSaveKeepLimit: number;
}

export interface BaiduQuota {
  total: number;
  used: number;
  free: number;
  expiresSoon: boolean;
}

export interface RemoteFile {
  path: string;
  fsId: number;
  size: number;
  md5?: string;
  isDir: boolean;
  serverMtime?: number;
}

export interface RemoteBodyPackage extends RemoteFile {
  versionId: string;
  packageSha256?: string;
  fileCount?: number;
  totalBytes?: number;
  createdAt?: string;
  syncState: "synced" | "remote_only" | "mismatch" | "unverified" | string;
  manifestVerified: boolean;
}

export interface RemoteBodyPackageList {
  packages: RemoteBodyPackage[];
  manifestAvailable: boolean;
  manifestStatus: "synced" | "missing" | "invalid" | string;
  manifestUpdatedAt?: string;
  warnings: string[];
}

export interface CloudGameSummary {
  gameKey: string;
  gameUid: string;
  displayName: string;
  executableRelativePath?: string;
  arguments: string[];
  workingDirectoryRelativePath?: string;
  versionId: string;
  packagePath: string;
  packageFsId: number;
  packageSize: number;
  packageSha256?: string;
  fileCount?: number;
  totalBytes?: number;
  createdAt?: string;
  installed: boolean;
  versions: CloudGameVersion[];
  hasCover?: boolean;
  coverFile?: RemoteFile;
}

export interface CloudGameVersion {
  versionId: string;
  path: string;
  fsId: number;
  size: number;
  packageSha256?: string;
  fileCount?: number;
  totalBytes?: number;
  createdAt?: string;
  syncState: string;
  manifestVerified: boolean;
}

export function listGames(): Promise<Game[]> {
  return invokeCommand<Game[]>("list_games");
}

export function getGame(gameUid: string): Promise<Game | null> {
  return invokeCommand<Game | null>("get_game", { gameUid });
}

export function renameGame(gameUid: string, newDisplayName: string): Promise<Game> {
  return invokeCommand<Game>("rename_game", { gameUid, newDisplayName });
}

export function saveGameCover(gameUid: string, originalBytes: number[], displayBytes: number[], originalExtension: string, crop: CoverCrop, position: CoverPosition): Promise<GameCover> {
  return invokeCommand<GameCover>("save_game_cover", { gameUid, originalBytes, displayBytes, originalExtension, crop, position });
}

export interface CaptureArmView {
  captureId: string;
  shortcut: string;
}

export function armGameCoverCapture(gameUid: string): Promise<CaptureArmView> {
  return invokeCommand<CaptureArmView>("arm_game_cover_capture", { gameUid });
}

export function discardGameCoverCapture(captureId: string): Promise<void> {
  return invokeCommand<void>("discard_game_cover_capture", { captureId });
}

export function getGameCover(gameUid: string): Promise<number[] | null> {
  return invokeCommand<number[] | null>("get_game_cover", { gameUid });
}

export function getGameCoverPath(gameUid: string): Promise<string | null> {
  return invokeCommand<string | null>("get_game_cover_path", { gameUid });
}

export function getGameCoverPaths(): Promise<Record<string, string>> {
  return invokeCommand<Record<string, string>>("get_game_cover_paths");
}

const cloudCoverRequests = new Map<string, { signature: string; promise: Promise<string | null> }>();
const verifiedCloudCoverUrls = new Map<string, string>();
const MAX_VERIFIED_CLOUD_COVERS = 300;
const cloudCoverWaiters: (() => void)[] = [];
let activeCloudCoverRequests = 0;

export function getVerifiedCloudGameCoverUrl(gameKey: string): string | undefined {
  return verifiedCloudCoverUrls.get(gameKey);
}

export function rememberCloudGameCoverUrl(gameKey: string, url: string): void {
  if (verifiedCloudCoverUrls.has(gameKey)) {
    verifiedCloudCoverUrls.delete(gameKey);
  }
  verifiedCloudCoverUrls.set(gameKey, url);
  if (verifiedCloudCoverUrls.size > MAX_VERIFIED_CLOUD_COVERS) {
    const oldest = verifiedCloudCoverUrls.keys().next().value;
    if (oldest !== undefined) verifiedCloudCoverUrls.delete(oldest);
  }
}

export function forgetCloudGameCoverUrl(gameKey: string): void {
  verifiedCloudCoverUrls.delete(gameKey);
}

export function clearCloudGameCoverCache(): void {
  verifiedCloudCoverUrls.clear();
}

async function requestCloudGameCover(gameKey: string, remoteCover: RemoteFile): Promise<string | null> {
  if (activeCloudCoverRequests >= 3) {
    await new Promise<void>((resolve) => cloudCoverWaiters.push(resolve));
  } else {
    activeCloudCoverRequests++;
  }
  try {
    return await invokeCommand<string | null>("get_cloud_game_cover_path", { gameKey, remoteCover });
  } finally {
    const resume = cloudCoverWaiters.shift();
    if (resume) resume();
    else activeCloudCoverRequests--;
  }
}

export function getCloudGameCoverPath(gameKey: string, remoteCover?: RemoteFile): Promise<string | null> {
  if (!remoteCover) return invokeCommand<string | null>("get_cloud_game_cover_path", { gameKey });
  const signature = JSON.stringify(remoteCover);
  const previous = cloudCoverRequests.get(gameKey);
  if (previous?.signature === signature) return previous.promise;
  const promise = (previous?.promise.catch(() => null) ?? Promise.resolve(null)).then(() =>
    requestCloudGameCover(gameKey, remoteCover),
  );
  cloudCoverRequests.set(gameKey, { signature, promise });
  const release = () => {
    if (cloudCoverRequests.get(gameKey)?.promise === promise) cloudCoverRequests.delete(gameKey);
  };
  void promise.then(release, release);
  return promise;
}

export function getCloudGameCoverPaths(): Promise<Record<string, string>> {
  return invokeCommand<Record<string, string>>("get_cloud_game_cover_paths");
}

export function getGameCoverUrl(gameUid: string, cacheKey?: string | number): string {
  const base = `http://gamesaver-cover.localhost/game/${encodeURIComponent(gameUid)}`;
  return cacheKey ? `${base}?v=${encodeURIComponent(cacheKey)}` : base;
}

export function getGameCoverCaptureUrl(captureId: string): string {
  return `http://gamesaver-cover.localhost/capture/${encodeURIComponent(captureId)}`;
}

export function getCloudGameCoverUrl(gameKey: string, cacheKey?: string): string {
  const base = `http://gamesaver-cover.localhost/cloud/${encodeURIComponent(gameKey)}`;
  return cacheKey ? `${base}?v=${encodeURIComponent(cacheKey)}` : base;
}

export function startAddGameTask(input: {
  displayName: string;
  gameKey: string;
  sourcePath: string;
  executablePath: string;
  allowLargeSource: boolean;
}): Promise<string> {
  return invokeCommand<string>("start_add_game_task", input);
}

/**
 * 取单个任务，**含 `result` 完整内容**。需要任务产物（例如分析结果、会话草稿）时用这个。
 */
export function getTask(taskId: string): Promise<AppTask> {
  return invokeCommand<AppTask>("get_task", { taskId });
}

/**
 * 任务列表（按创建时间降序）。
 *
 * **不含 `result`**：后端返回的是列表视图（`TaskSummary`），字段与 `AppTask` 一一对应，
 * 只少了 `result`。原因：`result` 没有体积上限，实测本机 42 条任务合计 2.32 MB，其中
 * **99.5% 是 `result`**（单个 `analyze_saves` 任务的 `transactionSummary` 就占 600 KB），
 * 而列表界面一个字段都不用，却每次轮询都要把它搬过 IPC 并在 WebView 里重新解析 ——
 * 空闲 10s 一次、有活跃任务 2s 一次，每个 `task-changed` 事件还会再触发一次。代价实测为
 * 主线程一次 14.72ms 的任务紧跟一次 V8 MajorGC。
 *
 * 需要 `result` 请用 {@link getTask}。
 */
export function listTasks(): Promise<AppTask[]> {
  return invokeCommand<AppTask[]>("list_tasks");
}

export function cancelTask(taskId: string): Promise<void> {
  return invokeCommand<void>("cancel_task", { taskId });
}

export function deleteTasks(taskIds: string[]): Promise<number> {
  return invokeCommand<number>("delete_tasks", { taskIds });
}

export interface LibrarySettings {
  libraryRoot: string;
  gamesPath: string;
  bodyPackagesPath: string;
  savesPath: string;
  gamesBytes: number;
  bodyPackagesBytes: number;
  savesBytes: number;
  coversBytes: number;
  totalBytes: number;
  fileCount: number;
  freeBytes: number;
  pendingMigrationSource: string | null;
  migrationWarning: string | null;
}

export function getLibrarySettings(): Promise<LibrarySettings> {
  return invokeCommand<LibrarySettings>("get_library_settings");
}

export interface GameStorageUsage {
  gameUid: string;
  displayName: string;
  gameBytes: number;
  packageBytes: number;
  saveBytes: number;
}

export interface LibraryStorageOverview {
  libraryRoot: string;
  totalBytes: number;
  freeBytes: number | null;
  sharedSaveBytes: number;
  otherBytes: number;
  games: GameStorageUsage[];
}

const STORAGE_OVERVIEW_FRESH_MS = 20_000;
let cachedStorageOverview: { data: LibraryStorageOverview; measuredAt: string; fetchedAt: number } | null = null;

export function getCachedLibraryStorageOverview(): { data: LibraryStorageOverview; measuredAt: string; stale: boolean } | null {
  if (!cachedStorageOverview) return null;
  return {
    data: cachedStorageOverview.data,
    measuredAt: cachedStorageOverview.measuredAt,
    stale: Date.now() - cachedStorageOverview.fetchedAt >= STORAGE_OVERVIEW_FRESH_MS,
  };
}

export function rememberLibraryStorageOverview(data: LibraryStorageOverview, measuredAt: string): void {
  cachedStorageOverview = { data, measuredAt, fetchedAt: Date.now() };
}

export function invalidateLibraryStorageOverviewCache(): void {
  cachedStorageOverview = null;
}

export function getLibraryStorageOverview(): Promise<LibraryStorageOverview> {
  return invokeCommand<LibraryStorageOverview>("get_library_storage_overview");
}

export function startSetLibraryRootTask(targetRoot: string): Promise<string> {
  return invokeCommand<string>("start_set_library_root_task", { targetRoot });
}

export function resumeLibraryMigrationTask(): Promise<string> {
  return invokeCommand<string>("resume_library_migration_task");
}

export function startSaveLearningTask(gameUid: string): Promise<string> {
  return invokeCommand<string>("start_save_learning_task", { gameUid });
}

export function getPendingGameSetup(gameUid?: string): Promise<{
  game: Game | null;
  session: SaveLearningSession | null;
  validationOnly: boolean;
  taskId: string | null;
  taskType: string | null;
}> {
  return invokeCommand("get_pending_game_setup", { gameUid: gameUid ?? null });
}

export function startSaveCandidateVerificationTask(gameUid: string, scopes: SaveScope[]): Promise<string> {
  return invokeCommand<string>("start_save_candidate_verification_task", { gameUid, scopes });
}

export function startFinishSaveLearningTask(sessionId: string): Promise<string> {
  return invokeCommand<string>("start_finish_save_learning_task", { sessionId });
}

export function cancelSaveLearning(sessionId: string): Promise<void> {
  return invokeCommand<void>("cancel_save_learning", { sessionId });
}

export function confirmSaveProfile(gameUid: string, scopes: SaveScope[], confidence: number, captureMode: string | null): Promise<SaveProfile> {
  return invokeCommand<SaveProfile>("confirm_save_profile", { gameUid, scopes, confidence, captureMode });
}

export function finishAddGameWithoutSaveProtection(gameUid: string): Promise<Game> {
  return invokeCommand<Game>("finish_add_game_without_save_protection", { gameUid });
}

/**
 * 只读推断一份存档范围初稿：不启动游戏、不采集 ETW。
 *
 * 返回结构与「完成学习」一致（`eventCaptureMode = "preview"`），所以审阅界面可以直接复用；
 * 证据等级一律是「待确认」—— 这条路没有任何写入证据。
 */
export function previewSaveScopes(gameUid: string): Promise<SaveLearningResult> {
  return invokeCommand<SaveLearningResult>("preview_save_scopes", { gameUid });
}

export function getSaveProfile(gameUid: string): Promise<SaveProfile | null> {
  return invokeCommand<SaveProfile | null>("get_save_profile", { gameUid });
}

export function updateSaveProfileKeepVersions(gameUid: string, keepVersions: number): Promise<SaveProfile> {
  return invokeCommand<SaveProfile>("update_save_profile_keep_versions", { gameUid, keepVersions });
}

export function rebindSaveScope(gameUid: string, scopeIndex: number, expectedRootPath: string, directory: string): Promise<SaveProfile> {
  return invokeCommand<SaveProfile>("rebind_save_scope", { gameUid, scopeIndex, expectedRootPath, directory });
}

export function discardPendingGame(gameUid: string): Promise<string> {
  return invokeCommand<string>("discard_pending_game", { gameUid });
}

export function removeGameFromLibrary(gameUid: string): Promise<void> {
  return invokeCommand<void>("remove_game_from_library", { gameUid });
}

export function retryGameRemoval(gameUid: string): Promise<string> {
  return invokeCommand<string>("retry_game_removal", { gameUid });
}

export function retryGameBodyUpdate(gameUid: string): Promise<string> {
  return invokeCommand<string>("retry_game_body_update", { gameUid });
}

export function openPathInExplorer(path: string): Promise<void> {
  return invokeCommand<void>("open_path_in_explorer", { path });
}

export interface DefaultSaveExclusions {
  excludePatterns: string[];
  excludeDirectories: string[];
}

export function getDefaultSaveExclusions(): Promise<DefaultSaveExclusions> {
  return invokeCommand<DefaultSaveExclusions>("get_default_save_exclusions");
}

export function getGameDetailView(gameUid: string): Promise<GameDetailView> {
  return invokeCommand<GameDetailView>("get_game_detail_view", { gameUid });
}

export function precheckGameLaunch(gameUid: string): Promise<LaunchPrecheck> {
  return invokeCommand<LaunchPrecheck>("precheck_game_launch", { gameUid });
}

export function launchGame(gameUid: string): Promise<string> {
  return invokeCommand<string>("launch_game", { gameUid });
}

/**
 * 用户确认「知悉存档风险、仍要退出」后调用，结束 GameSaver 进程。
 *
 * 后端在检测到有游戏运行却收到关闭请求时会拦截关闭，并推送
 * `app-exit-blocked`；只有经过本命令才会真正退出。
 */
export function confirmAppExit(): Promise<void> {
  return invokeCommand<void>("confirm_app_exit");
}

export function getGameRuntime(gameUid: string): Promise<GameRuntime | null> {
  return invokeCommand<GameRuntime | null>("get_game_runtime", { gameUid });
}

export function listSaveVersions(gameUid: string): Promise<SaveVersion[]> {
  return invokeCommand<SaveVersion[]>("list_save_versions", { gameUid });
}

export function restoreSaveVersion(gameUid: string, versionId: string): Promise<string> {
  return invokeCommand<string>("restore_save_version", { gameUid, versionId });
}

export function deleteSaveVersion(gameUid: string, versionId: string): Promise<string> {
  return invokeCommand<string>("delete_save_version", { gameUid, versionId });
}

export function pruneSaveVersions(gameUid: string, keepVersions: number): Promise<string> {
  return invokeCommand<string>("prune_save_versions", { gameUid, keepVersions });
}

export function listGameBodyVersions(gameUid: string): Promise<GameBodyVersion[]> {
  return invokeCommand<GameBodyVersion[]>("list_game_body_versions", { gameUid });
}

export function updateGameBody(gameUid: string, sourcePath: string): Promise<string> {
  return invokeCommand<string>("update_game_body", { gameUid, sourcePath });
}

export function packageGameBody(gameUid: string): Promise<string> {
  return invokeCommand<string>("package_game_body", { gameUid });
}

export function deleteGameBodyPackage(gameUid: string, versionId: string): Promise<string> {
  return invokeCommand<string>("delete_game_body_package", { gameUid, versionId });
}

export function uninstallGameBody(gameUid: string): Promise<string> {
  return invokeCommand<string>("uninstall_game_body", { gameUid });
}

export function getBaiduStatus(): Promise<BaiduStatus> {
  return invokeCommand<BaiduStatus>("get_baidu_status");
}

export function getBaiduConfig(): Promise<BaiduConfigView> {
  return invokeCommand<BaiduConfigView>("get_baidu_config");
}

export function saveBaiduConfig(appKey: string, secretKey: string): Promise<BaiduConfigView> {
  return invokeCommand<BaiduConfigView>("save_baidu_config", { appKey, secretKey });
}

export function setBaiduAutoUpload(enabled: boolean): Promise<BaiduConfigView> {
  return invokeCommand<BaiduConfigView>("set_baidu_auto_upload", { enabled });
}

export function buildBaiduAuthorizeUrl(): Promise<string> {
  return invokeCommand<string>("build_baidu_authorize_url");
}

export function openBaiduAuthorizePage(): Promise<string> {
  return invokeCommand<string>("open_baidu_authorize_page");
}

export function openBaiduDeveloperPage(page: "console" | "docs"): Promise<void> {
  return invokeCommand<void>("open_baidu_developer_page", { page });
}

export function exchangeBaiduCode(code: string): Promise<void> {
  return invokeCommand<void>("exchange_baidu_code", { code });
}

export interface CloudAccountStatus {
  profileAvailable: boolean;
  remoteSize?: number;
  remoteUpdatedAt?: number;
}

export function getCloudAccountStatus(): Promise<CloudAccountStatus> {
  return invokeCommand<CloudAccountStatus>("get_cloud_account_status");
}

export function startUploadCloudAccountTask(): Promise<string> {
  return invokeCommand<string>("start_upload_cloud_account_task");
}

export function startDownloadCloudAccountTask(): Promise<string> {
  return invokeCommand<string>("start_download_cloud_account_task");
}

export function getBaiduQuota(): Promise<BaiduQuota> {
  return invokeCommand<BaiduQuota>("get_baidu_quota");
}

export interface CloudGamePage {
  games: CloudGameSummary[];
  page: number;
  pageSize: number;
  totalCount: number;
  totalPages: number;
  hasMore: boolean;
  cacheTtlMs?: number;
}

export function getCachedCloudGames(page = 1, pageSize = 9, search?: string): Promise<CloudGamePage | null> {
  return invokeCommand<CloudGamePage | null>("get_cached_cloud_games", {
    page,
    pageSize,
    search: search?.trim() || undefined,
  });
}

export function listCloudGames(page = 1, pageSize = 9, search?: string, force = false): Promise<CloudGamePage> {
  return invokeCommand<CloudGamePage>("list_cloud_games", {
    page,
    pageSize,
    search: search?.trim() || undefined,
    force,
  });
}

export function getCloudGameCover(gameKey: string): Promise<number[] | null> {
  return invokeCommand<number[] | null>("get_cloud_game_cover", { gameKey });
}

export function installCloudGame(gameUid: string, gameKey: string | undefined, remotePath: string, remoteFsId?: number, replaceExisting = false): Promise<string> {
  return invokeCommand<string>("install_cloud_game", { gameUid, gameKey, remotePath, remoteFsId, replaceExisting });
}

export function listRemoteBodyPackages(gameUid: string): Promise<RemoteBodyPackageList> {
  return invokeCommand<RemoteBodyPackageList>("list_remote_body_packages", { gameUid });
}

export function repairCloudBodyManifest(gameUid: string): Promise<string> {
  return invokeCommand<string>("repair_cloud_body_manifest", { gameUid });
}

export function uploadGameBodyPackage(gameUid: string, versionId: string): Promise<string> {
  return invokeCommand<string>("upload_game_body_package", { gameUid, versionId });
}

export function downloadGameBodyPackage(gameUid: string, remotePath: string, remoteFsId?: number): Promise<string> {
  return invokeCommand<string>("download_game_body_package", { gameUid, remotePath, remoteFsId });
}

export function deleteRemoteBodyPackage(gameUid: string, gameKey: string, remotePath: string, remoteFsId?: number): Promise<string> {
  return invokeCommand<string>("delete_remote_body_package", { gameUid, gameKey, remotePath, remoteFsId });
}

export function updateBaiduSaveSyncSettings(
  autoSyncSave: boolean,
  checkCloudSaveOnLaunch: boolean,
  cloudSaveKeepLimit: number,
): Promise<BaiduConfigView> {
  return invokeCommand<BaiduConfigView>("update_baidu_save_sync_settings", {
    autoSyncSave,
    checkCloudSaveOnLaunch,
    cloudSaveKeepLimit,
  });
}

export function getCloudSaveStatus(gameUid: string): Promise<import("./domain/game").CloudSaveSyncStatusView> {
  return invokeCommand<import("./domain/game").CloudSaveSyncStatusView>("get_cloud_save_status", { gameUid });
}

export function getCloudSaveOverview(gameUid: string): Promise<import("./domain/game").CloudSaveOverview> {
  return invokeCommand<import("./domain/game").CloudSaveOverview>("get_cloud_save_overview", { gameUid });
}

export function listCloudSaveVersions(gameUid: string): Promise<import("./domain/game").CloudSaveManifestVersion[]> {
  return invokeCommand<import("./domain/game").CloudSaveManifestVersion[]>("list_cloud_save_versions", { gameUid });
}

export function startUploadSaveVersionTask(gameUid: string, versionId: string): Promise<string> {
  return invokeCommand<string>("start_upload_save_version_task", { gameUid, versionId });
}

export function startRestoreCloudSaveTask(gameUid: string, versionId: string): Promise<string> {
  return invokeCommand<string>("start_restore_cloud_save_task", { gameUid, versionId });
}

export function deleteCloudSaveVersion(gameUid: string, versionId: string): Promise<import("./domain/game").CloudSaveManifestVersion[]> {
  return invokeCommand<import("./domain/game").CloudSaveManifestVersion[]>("delete_cloud_save_version", { gameUid, versionId });
}

export type { SaveLearningResult, SaveLearningSession };
