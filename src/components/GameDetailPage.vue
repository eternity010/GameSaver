<script setup lang="ts">
import { computed, nextTick, onMounted, onUnmounted, ref, watch } from "vue";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { open } from "@tauri-apps/plugin-dialog";
import { AlertTriangle, Archive, ArrowLeft, Camera, Check, CheckCircle2, Clock3, Cloud, CloudDownload, CloudUpload, Folder, FolderOpen, Gamepad2, HardDrive, ImagePlus, LoaderCircle, Pencil, Play, RefreshCw, RotateCcw, Settings, ShieldCheck, Trash2, Upload, X } from "@lucide/vue";
import { armGameCoverCapture, backupSaveNow, confirmAction, deleteCloudSaveVersion, deleteGameBodyPackage, deleteSaveVersion, discardGameCoverCapture, getBaiduConfig, getBaiduStatus, getCloudSaveOverview, getGameCover, getGameCoverCaptureUrl, getGameCoverUrl, getGameDetailView, getGameRuntime, getSaveProfile, getTask, launchGame, listGameBodyVersions, openPathInExplorer, packageGameBody, precheckGameLaunch, pruneSaveVersions, rebindSaveScope, removeGameFromLibrary, renameGame, restoreSaveVersion, saveGameCover, startRestoreCloudSaveTask, startUploadSaveVersionTask, uninstallGameBody, updateGameBody, uploadGameBodyPackage, updateSaveProfileKeepVersions } from "../api";
import type { BaiduConfigView, BaiduStatus } from "../api";
import { gameStatusLabel, needsStoreUpload } from "../domain/game";
import type { CloudSaveManifestVersion, CloudSaveSyncStatusView, CoverCrop, CoverPosition, Game, GameBodyVersion, GameRuntime, LaunchPrecheck, SaveProfile, SaveRootType, SaveScope, SaveVersionSummary } from "../domain/game";
import { useTaskFeed } from "../taskFeed";
import {
  getCachedCloudSaveOverview,
  getCloudCacheEpoch,
  getStorageCacheEpoch,
  invalidateCloudCaches,
  invalidateLocalStorageCaches,
  rememberCloudSaveOverview,
} from "../cacheControl";
import { showToast } from "../toast";

const props = defineProps<{
  game: Game;
  initialError?: string;
  initialOpenCloudDrawer?: boolean;
  cloudDrawerRequestKey?: number;
  coverUrl?: string;
  pendingCoverCapture?: { captureId: string; gameUid: string } | null;
}>();
const emit = defineEmits<{
  back: [];
  refresh: [];
  settings: [];
  resumeSetup: [];
  findInStore: [];
  captureHandled: [captureId: string];
}>();
const taskFeed = useTaskFeed();

const precheck = ref<LaunchPrecheck | null>(null);
const runtime = ref<GameRuntime | null>(null);
const versions = ref<SaveVersionSummary[]>([]);
const bodyVersions = ref<GameBodyVersion[]>([]);
const cloudSaveStatus = ref<CloudSaveSyncStatusView | null>(null);
const cloudSaveVersions = ref<CloudSaveManifestVersion[]>([]);
const backupBusy = ref(false);
const cloudSaveDrawerOpen = ref(Boolean(props.initialOpenCloudDrawer));
const manageMenuOpen = ref(false);
const activeTab = ref<"saves" | "scopes" | "body">("saves");
const localZipCount = computed(() => bodyVersions.value.filter((version) => version.packageSize != null).length);
const hasLaunchIssues = computed(() => Boolean(precheck.value && (!precheck.value.canLaunch || precheck.value.issues.length > 0)));
const showHeroSubtitle = computed(() => Boolean(
  message.value
  || runtime.value
  || needsGameBody.value
  || props.game.lifecycle === "pending_setup"
  || hasLaunchIssues.value,
));
const hasPendingUploadedPackage = computed(() => Boolean(
  props.game.pendingBodyUpload?.packageVersionIds.some((id) =>
    bodyVersions.value.some((version) => version.versionId === id && version.packageSize != null),
  ),
));

function runManagedAction(action: () => void) {
  manageMenuOpen.value = false;
  action();
}
const cloudSaveLoading = ref(false);
const cloudSaveLoaded = ref(false);
const cloudSaveError = ref("");
const baiduStatus = ref<BaiduStatus | null>(null);
const baiduConfig = ref<BaiduConfigView | null>(null);
const cloudConnectionLoading = ref(true);
const loading = ref(true);
const busy = ref(false);
const bodyPackageTransfer = trackDetailTransfer("package_game_body", "创建游戏本体包");
const saveUploadTransfer = trackDetailTransfer("sync_cloud_save", "上传云端存档");
const cloudRestoreActive = computed(() => taskFeed.tasks.value.some((task) =>
  task.gameUid === props.game.gameUid && task.taskType === "restore_cloud_save" &&
  (task.status === "pending" || task.status === "running"),
));
const foregroundBlocked = computed(() => busy.value || cloudRestoreActive.value);
const exclusiveBusy = computed(() => foregroundBlocked.value || bodyPackageTransfer.active.value || saveUploadTransfer.active.value);
const canPackageBody = computed(() => !foregroundBlocked.value && !bodyPackageTransfer.active.value && !runtime.value && precheck.value?.canLaunch);
const canUploadSave = computed(() => saveProtectionEnabled.value && !foregroundBlocked.value && !saveUploadTransfer.active.value && !runtime.value && baiduReady());
const canSyncLatest = computed(() => canUploadSave.value && cloudSaveLoaded.value && !cloudSaveLoading.value &&
  (!bodyPackageTransfer.active.value || cloudSaveStatus.value?.syncState === "local_ahead" || cloudSaveStatus.value?.syncState === "no_cloud_saves"));
const launchPending = ref(false);
const selectingBodyFolder = ref(false);
const needsGameBody = computed(() => {
  const check = precheck.value;
  const canRepair = props.game.lifecycle === "active" || props.game.lifecycle === "needs_repair";
  return !!check && !runtime.value && canRepair && (!check.bodyDirectoryExists || !check.executableExists);
});
const bodyActionBlocked = computed(() => exclusiveBusy.value || !!runtime.value || selectingBodyFolder.value);
const error = ref(props.initialError || "");
const message = ref("");
const heroTitle = computed(() => {
  if (needsGameBody.value) return "需要游戏本体";
  if (props.game.lifecycle === "pending_setup") return "需要完成设置";
  if (precheck.value) return precheck.value.canLaunch ? "准备就绪" : "启动前需要处理";
  return props.game.health === "ready" ? "环境检测中..." : "需要处理";
});
const heroDescription = computed(() => {
  if (message.value) return message.value;
  if (needsGameBody.value) return "从商店下载云端版本，或选择电脑上的游戏文件夹。";
  const check = precheck.value;
  if (!check) return "正在核对启动程序与存档保护配置...";
  if (!check.canLaunch) return "完成下方检查后才能启动游戏。";
  return check.saveProfileReady ? "游戏本体和存档保护配置均可用。" : "游戏本体可启动，未启用存档保护。";
});
const taskProgress = ref(0);
const keepVersions = ref(5);
const saveProfile = ref<SaveProfile | null>(null);
const saveProtectionEnabled = computed(() => precheck.value?.saveProfileReady ?? Boolean(props.game.saveProfileId));
const canConfigureSaveProtection = computed(() => props.game.lifecycle === "active" && !props.game.saveProfileId);

function configureSaveProtection() {
  if (!canConfigureSaveProtection.value || exclusiveBusy.value || runtime.value || !precheck.value?.canLaunch) return;
  emit("resumeSetup");
}

const rootTypeLabel: Record<SaveRootType, string> = {
  managed_game: "游戏目录",
  app_data: "AppData",
  local_app_data: "LocalAppData",
  local_low: "LocalLow",
  documents: "文档",
  saved_games: "Saved Games",
  user_profile: "用户目录",
  custom: "自定义目录",
  program_data: "ProgramData",
};

function cleanDisplayPath(rawPath: string): string {
  return rawPath.replace(/^\\\\\?\\UNC\\/i, "\\\\").replace(/^\\\\\?\\/i, "");
}

function formatScopeDisplay(scope: SaveScope): string {
  const clean = cleanDisplayPath(scope.rootPath);
  if (scope.rootType === "managed_game" && props.game?.managedPath) {
    const normManaged = cleanDisplayPath(props.game.managedPath)
      .replace(/[/\\]+/g, "\\")
      .replace(/\\+$/, "")
      .toLowerCase();
    const normClean = clean.replace(/[/\\]+/g, "\\").replace(/\\+$/, "").toLowerCase();
    if (normClean === normManaged) {
      return "<游戏根目录>";
    }
    if (normClean.startsWith(normManaged + "\\")) {
      const sub = clean.slice(cleanDisplayPath(props.game.managedPath).length).replace(/^[/\\]+/, "");
      return `<游戏根目录>\\${sub}`;
    }
  }
  return clean;
}

async function openFolder(path: string) {
  try {
    await openPathInExplorer(cleanDisplayPath(path));
  } catch (reason) {
    error.value = `打开目录失败：${String(reason)}`;
  }
}

async function changeSaveDirectory(scope: SaveScope, scopeIndex: number) {
  if (exclusiveBusy.value || runtime.value) return;
  busy.value = true;
  try {
    const selected = await open({
      title: "为此存档范围选择新的目录",
      directory: true,
      multiple: false,
      defaultPath: cleanDisplayPath(scope.rootPath),
    });
    if (!selected || typeof selected !== "string") {
      return;
    }
    error.value = "";
    message.value = "正在更新存档保护目录...";
    const updated = await rebindSaveScope(props.game.gameUid, scopeIndex, scope.rootPath, selected);
    saveProfile.value = updated;
    message.value = `存档保护目录已更新为：${selected}`;
    showToast("存档保护目录已更新", { kind: "success" });
    emit("refresh");
  } catch (reason) {
    error.value = `更新存档目录失败：${String(reason)}`;
  } finally {
    busy.value = false;
  }
}

const coverInput = ref<HTMLInputElement | null>(null);
const coverDisplayUrl = ref(props.coverUrl || "");
const coverSourceUrl = ref("");
const coverImage = ref<HTMLImageElement | null>(null);
const coverOriginalBytes = ref<number[]>([]);
const coverOriginalExtension = ref("jpg");
const coverEditorOpen = ref(false);
const coverSaving = ref(false);
const coverLoading = ref(false);
const coverError = ref("");
const coverCapturePending = ref(false);
const coverCaptureId = ref("");
const coverCaptureShortcut = ref("");
const coverZoom = ref(1);
const coverOffsetX = ref(0);
const coverOffsetY = ref(0);
const coverDragging = ref(false);
let coverPointerX = 0;
let coverPointerY = 0;
let coverLoadToken = 0;
let coverCaptureToken = 0;
let coverCaptureLoadingId = "";
let cancelCoverLoad: (() => void) | undefined;
let stopCoverCaptureReady: UnlistenFn | undefined;
let stopCoverCaptureFailed: UnlistenFn | undefined;
let stopRuntimeChanged: UnlistenFn | undefined;
let stopTaskChanged: UnlistenFn | undefined;
let detailListenersDisposed = false;
const COVER_STAGE_WIDTH = 640;
const COVER_STAGE_HEIGHT = 360;
/**
 * 会话跟踪的兜底周期。
 *
 * 正常情况下会话状态由后端推送（`runtime-changed` / `task-changed`）驱动，这里
 * 只在事件丢失时才生效。此前是整场游戏会话 700ms 不息轮询，而一场会话里真正
 * 有意义的变化只有三次（开始运行 / 游戏退出 / 存档提交完成）。
 */
const TASK_POLL_FALLBACK_MS = 5000;
/** 连续到达的任务变化事件合并成一个复核窗口。 */
const TASK_EVENT_DEBOUNCE_MS = 120;
let pollTimer: ReturnType<typeof setTimeout> | undefined;
let taskEventTimer: ReturnType<typeof setTimeout> | undefined;
// 当前正在轮询的活跃任务 id；任务进入终态后立即清空，以免阻挡同游戏的后续事件。
let watchedTaskId: string | undefined;
// 已完成并处理过的任务 id 集合，防止 runtime 尚未摘除前 reattachRuntimeTask 重复接回造成死循环。
const completedWatchedTaskIds = new Set<string>();
let taskReadGeneration = 0;
let refreshGeneration = 0;
let cloudOverviewPromise: Promise<void> | null = null;
let cloudOverviewGameUid = "";
let cloudOverviewGeneration = 0;

const renaming = ref(false);
const editingName = ref("");
const renameSaving = ref(false);
const renameError = ref("");
const nameInputRef = ref<HTMLInputElement | null>(null);

function startRename() {
  editingName.value = props.game.displayName;
  renameError.value = "";
  renaming.value = true;
  void nextTick(() => {
    nameInputRef.value?.focus();
    nameInputRef.value?.select();
  });
}

function cancelRename() {
  renaming.value = false;
  renameError.value = "";
}

async function submitRename() {
  const trimmed = editingName.value.trim();
  if (!trimmed) {
    renameError.value = "游戏名称不能为空";
    return;
  }
  if (trimmed === props.game.displayName) {
    renaming.value = false;
    return;
  }
  renameSaving.value = true;
  renameError.value = "";
  try {
    const updated = await renameGame(props.game.gameUid, trimmed);
    props.game.displayName = updated.displayName;
    renaming.value = false;
    invalidateLocalStorageCaches();
    showToast(`已重命名为「${updated.displayName}」`, { kind: "success" });
    emit("refresh");
  } catch (reason) {
    renameError.value = String(reason);
  } finally {
    renameSaving.value = false;
  }
}

async function refresh(forceCloudOverview = true) {
  const gameUid = props.game.gameUid;
  const generation = ++refreshGeneration;
  cloudOverviewGeneration++;
  cloudOverviewPromise = null;
  loading.value = true;
  error.value = "";
  cloudSaveError.value = "";
  // 切换游戏回来若命中 60s 短缓存，先 0ms 回填上次云同步摘要，消除“查询中...”闪烁；
  // 若需要复查（显式刷新或缓存过期/被跨页失效），则用 cloudSaveLoading 守住「同步最新」按钮。
  const cachedOverview = getCachedCloudSaveOverview(gameUid);
  if (cachedOverview && (!cloudSaveLoaded.value || cloudOverviewGameUid !== gameUid)) {
    cloudSaveStatus.value = cachedOverview.data.status;
    cloudSaveVersions.value = cachedOverview.data.versions;
    cloudOverviewGameUid = gameUid;
    cloudSaveLoaded.value = true;
    cloudConnectionLoading.value = false;
  } else if (!cloudSaveLoaded.value || cloudOverviewGameUid !== gameUid) {
    cloudSaveLoaded.value = false;
    cloudConnectionLoading.value = true;
  }
  const needCloudRefresh = forceCloudOverview || !cachedOverview || cachedOverview.stale;
  if (needCloudRefresh) cloudSaveLoading.value = true;
  void refreshCloudState(gameUid, generation, needCloudRefresh);
  try {
    const detail = await getGameDetailView(gameUid);
    if (generation !== refreshGeneration || gameUid !== props.game.gameUid) return;
    precheck.value = detail.precheck;
    versions.value = detail.versions;
    runtime.value = detail.runtime;
    // 会话可能从组件卸载期间延续下来：拿到 runtime 就立刻接回轮询。
    reattachRuntimeTask();
    bodyVersions.value = detail.bodyVersions;
    saveProfile.value = detail.saveProfile;
    if (detail.saveProfile?.keepVersions) {
      keepVersions.value = detail.saveProfile.keepVersions;
    }
  } catch (reason) {
    if (generation !== refreshGeneration || gameUid !== props.game.gameUid) return;
    error.value = String(reason);
  } finally {
    if (generation === refreshGeneration && gameUid === props.game.gameUid) {
      loading.value = false;
    }
  }
}

async function refreshCloudState(gameUid: string, generation: number, forceOverview = false) {
  try {
    const [nextBaiduStatus, nextBaiduConfig] = await Promise.all([
      getBaiduStatus(),
      getBaiduConfig(),
    ]);
    if (generation !== refreshGeneration || gameUid !== props.game.gameUid) return;
    baiduStatus.value = nextBaiduStatus;
    baiduConfig.value = nextBaiduConfig;
    cloudConnectionLoading.value = false;
    if (baiduReady()) {
      if (forceOverview || !cloudSaveLoaded.value || cloudOverviewGameUid !== gameUid) {
        await loadCloudSaveOverview(forceOverview);
      } else {
        cloudSaveLoading.value = false;
      }
    } else {
      cloudOverviewGeneration++;
      cloudOverviewPromise = null;
      cloudSaveStatus.value = null;
      cloudSaveVersions.value = [];
      cloudSaveLoaded.value = true;
      // 没走 loadCloudSaveOverview，它不会替我们收尾（refresh() 已先置位）。
      cloudSaveLoading.value = false;
    }
  } catch (reason) {
    if (generation !== refreshGeneration || gameUid !== props.game.gameUid) return;
    cloudOverviewGeneration++;
    cloudOverviewPromise = null;
    cloudConnectionLoading.value = false;
    cloudSaveError.value = String(reason);
    cloudSaveLoaded.value = true;
    cloudSaveLoading.value = false;
  }
}

function loadCloudSaveOverview(force = false): Promise<void> {
  if (detailListenersDisposed) return Promise.resolve();
  const gameUid = props.game.gameUid;
  if (!force && cloudOverviewPromise && cloudOverviewGameUid === gameUid) {
    return cloudOverviewPromise;
  }
  if (!force && cloudSaveLoaded.value && cloudOverviewGameUid === gameUid) {
    return Promise.resolve();
  }

  const generation = ++cloudOverviewGeneration;
  const startedStorageEpoch = getStorageCacheEpoch();
  const startedCloudEpoch = getCloudCacheEpoch();
  const isCurrent = () => !detailListenersDisposed && generation === cloudOverviewGeneration && gameUid === props.game.gameUid;
  cloudOverviewGameUid = gameUid;
  cloudSaveLoading.value = true;
  cloudSaveError.value = "";
  const request = getCloudSaveOverview(gameUid)
    .then((overview) => {
      if (!isCurrent()) return;
      cloudSaveStatus.value = overview.status;
      cloudSaveVersions.value = overview.versions;
      cloudSaveLoaded.value = true;
      rememberCloudSaveOverview(gameUid, overview, startedStorageEpoch, startedCloudEpoch);
    })
    .catch((reason) => {
      if (!isCurrent()) return;
      cloudSaveStatus.value = null;
      cloudSaveVersions.value = [];
      cloudSaveError.value = String(reason);
      cloudSaveLoaded.value = true;
    })
    .finally(() => {
      if (isCurrent() && cloudOverviewPromise === request) {
        cloudOverviewPromise = null;
        cloudSaveLoading.value = false;
      }
    });
  cloudOverviewPromise = request;
  return request;
}

async function uploadSave(version: SaveVersionSummary) {
  if (!canUploadSave.value) return;
  await saveUploadTransfer.start(() => startUploadSaveVersionTask(props.game.gameUid, version.versionId));
}

async function openCloudSaveDrawer() {
  cloudSaveDrawerOpen.value = true;
  if (!baiduReady()) return;
  await loadCloudSaveOverview();
}

async function restoreCloudSave(cloudVersion: CloudSaveManifestVersion) {
  if (exclusiveBusy.value || runtime.value) return;
  busy.value = true;
  error.value = "";
  message.value = "正在从云端还原存档";
  try {
    await watchTask(await startRestoreCloudSaveTask(props.game.gameUid, cloudVersion.versionId));
  } catch (reason) {
    busy.value = false;
    error.value = String(reason);
  }
}

async function deleteCloudSave(cloudVersion: CloudSaveManifestVersion) {
  if (exclusiveBusy.value || runtime.value) return;
  if (!(await confirmAction(`确定从百度网盘中删除 ${formatDate(cloudVersion.createdAt)} 的云端存档吗？`))) return;
  busy.value = true;
  error.value = "";
  message.value = "正在删除云端存档";
  try {
    await deleteCloudSaveVersion(props.game.gameUid, cloudVersion.versionId);
    cloudSaveLoaded.value = false;
    invalidateCloudCaches();
    await loadCloudSaveOverview(true);
    message.value = "云端存档已删除";
    showToast("云端存档已删除", { kind: "success" });
  } catch (reason) {
    error.value = String(reason);
  } finally {
    busy.value = false;
  }
}

async function backupCurrentSave() {
  if (backupBusy.value || exclusiveBusy.value || runtime.value) return;
  backupBusy.value = true;
  error.value = "";
  try {
    const createdVersionId = await backupSaveNow(props.game.gameUid);
    invalidateLocalStorageCaches();
    invalidateCloudCaches();
    await refresh(true);
    emit("refresh");
    if (createdVersionId) {
      showToast("已将本地最新存档备份为新版本", { kind: "success" });
    } else {
      showToast("本地存档与当前版本一致，无需重复备份", { kind: "info" });
    }
  } catch (reason) {
    error.value = String(reason);
  } finally {
    backupBusy.value = false;
  }
}

async function syncLatestSave() {
  if (!canSyncLatest.value) return;
  if (!cloudSaveStatus.value) return;
  if (cloudSaveStatus.value.syncState === "local_ahead" || cloudSaveStatus.value.syncState === "no_cloud_saves") {
    const latest = versions.value.find((version) => version.isCurrent);
    if (latest) await uploadSave(latest);
  } else if (cloudSaveStatus.value.syncState === "cloud_ahead") {
    const latestCloud = cloudSaveVersions.value.find((version) => version.versionId === cloudSaveStatus.value?.latestCloudVersionId);
    if (latestCloud) await restoreCloudSave(latestCloud);
  } else if (cloudSaveStatus.value.syncState === "conflict") {
    cloudSaveDrawerOpen.value = true;
    showToast("本地与云端存档存在冲突，请在云端存档列表中手动选择", { kind: "warning" });
  } else {
    await refresh(true);
  }
}

function cloudSaveStatusText(): string {
  if (saveUploadTransfer.active.value) return "正在同步至云端...";
  if (cloudRestoreActive.value) return "正在从云端还原...";
  // 只有还没有任何摘要时才报「查询中」；已有摘要时不因一次后台复查把徽标刷掉。
  if (!cloudSaveStatus.value && (cloudConnectionLoading.value || cloudSaveLoading.value)) return "查询中...";
  if (!baiduReady()) return "网盘未连接";
  if (cloudSaveError.value) return "读取失败";
  if (!cloudSaveStatus.value) return "等待查询";
  switch (cloudSaveStatus.value.syncState) {
    case "synced":
      return cloudSaveStatus.value.localUncommittedChanges ? "本地磁盘有未备份改动" : "已与云端同步";
    case "local_ahead":
      return "本地有待同步新存档";
    case "cloud_ahead":
      return "云端有更新的存档进度";
    case "no_cloud_saves":
      return "云端暂无存档";
    case "offline":
      return "离线 / 未连接";
    case "conflict":
      return "本地与云端版本不同，请手动选择";
    default:
      return "状态正常";
  }
}

function cloudSaveStatusBadgeClass(): string {
  if (saveUploadTransfer.active.value || cloudRestoreActive.value) return "badge-cloud";
  if (!baiduReady()) return "badge-offline";
  if (!cloudSaveStatus.value) return "";
  switch (cloudSaveStatus.value.syncState) {
    case "synced":
      return cloudSaveStatus.value.localUncommittedChanges ? "badge-ahead" : "badge-synced";
    case "local_ahead":
      return "badge-ahead";
    case "cloud_ahead":
      return "badge-cloud";
    case "no_cloud_saves":
      return "badge-empty";
    case "conflict":
      return "badge-ahead";
    default:
      return "";
  }
}

/**
 * 启动按钮的文案与可用性由 `runtime` 决定 —— 它才是「游戏是否在运行」的唯一真相源。
 *
 * 此前只看 `busy`：一旦离开详情页再回来，`busy` 归 false 而游戏仍在运行，
 * 按钮就显示成「启动游戏」且可点，点下去才由后端报「游戏已经在运行」。
 * `launchPending` 只覆盖「命令已发出、后端 runtime 尚未反映」的短窗口，
 * 不用 `busy` 是为了避免把上传/还原等其它任务的 busy 误读成"正在启动"。
 */
const launchButton = computed<{ label: string; disabled: boolean; spinning: boolean }>(() => {
  const status = runtime.value?.status;
  const spinning =
    status === "launching" ||
    status === "saving" ||
    launchPending.value ||
    (loading.value && !precheck.value);
  let label = "启动游戏";
  if (status) label = runtimeLabel(status);
  else if (launchPending.value) label = "正在启动游戏";
  else if (loading.value && !precheck.value) label = "检测中...";
  return {
    label,
    disabled: !!runtime.value || exclusiveBusy.value || !precheck.value?.canLaunch,
    spinning,
  };
});

async function confirmCloudSaveBeforeLaunch(): Promise<boolean> {
  if (!saveProtectionEnabled.value || !baiduReady() || !baiduConfig.value?.checkCloudSaveOnLaunch) {
    return true;
  }
  const cached = getCachedCloudSaveOverview(props.game.gameUid);
  const needsFreshCheck = !cloudSaveLoaded.value || cloudSaveLoading.value || !cached || cached.stale;
  if (needsFreshCheck) {
    await Promise.race([
      loadCloudSaveOverview(Boolean(cloudSaveLoaded.value && (!cached || cached.stale))).catch(() => {}),
      new Promise<void>((resolve) => setTimeout(resolve, 2500)),
    ]);
  }
  const status = cloudSaveStatus.value;
  if (!status || (status.syncState !== "cloud_ahead" && status.syncState !== "conflict")) {
    return true;
  }
  const cloudTime = status.latestCloudCreatedAt ? `（${formatDate(status.latestCloudCreatedAt)}）` : "";
  const prompt = status.syncState === "conflict"
    ? `本地存档与百度网盘云端存档版本存在冲突${cloudTime}。\n\n点击「确定」直接用当前本地存档启动；点击「取消」暂不启动并打开云端存档列表手动选择。`
    : `检测到百度网盘存在更新的跨设备存档${cloudTime}。\n\n点击「确定」直接用当前本地存档启动；点击「取消」暂不启动并打开云端存档列表进行还原。`;
  const proceed = await confirmAction(prompt);
  if (!proceed) {
    cloudSaveDrawerOpen.value = true;
  }
  return proceed;
}

async function start() {
  // runtime 是唯一真相源：只要后端报告有 runtime，就绝不再拉起。
  if (exclusiveBusy.value || runtime.value || !precheck.value?.canLaunch) return;
  const gameUid = props.game.gameUid;
  busy.value = true;
  launchPending.value = true;
  error.value = "";
  message.value = "正在检查启动环境";
  try {
    const shouldLaunch = await confirmCloudSaveBeforeLaunch();
    if (!shouldLaunch || detailListenersDisposed || gameUid !== props.game.gameUid) {
      return;
    }
    message.value = "正在启动游戏";
    await watchTask(await launchGame(gameUid));
  } catch (reason) {
    if (gameUid === props.game.gameUid) error.value = String(reason);
  } finally {
    // 这场会话可能跨越「用户切到了别的游戏」：只有仍然是同一场时才回收这些 UI
    // 状态，否则会把新游戏的进度面板一起清掉。
    if (gameUid === props.game.gameUid) {
      launchPending.value = false;
      busy.value = false;
    }
  }
}

async function watchTask(taskId: string, gameUid: string = props.game.gameUid) {
  // 会话属于某个具体游戏：组件已经切到别的游戏时不再跟踪，否则上一场的
  // message / 进度条会被写进当前页面。回到该游戏时 refresh() 会重新接回。
  if (detailListenersDisposed || gameUid !== props.game.gameUid) {
    // 组件已切到别的游戏：静默结束本场轮询。切换时的 watcher 已经停过定时器，
    // 这里**不能**再 stopPolling —— 那会误杀新游戏刚建立的轮询。
    if (watchedTaskId === taskId) watchedTaskId = undefined;
    return;
  }
  stopPolling();
  const generation = ++taskReadGeneration;
  watchedTaskId = taskId;
  busy.value = true;
  const isCurrent = () => !detailListenersDisposed && gameUid === props.game.gameUid && generation === taskReadGeneration;
  try {
    const task = await getTask(taskId);
    if (!isCurrent()) return;
    const nextRuntime = await getGameRuntime(gameUid);
    if (!isCurrent()) return;
    runtime.value = nextRuntime;
    message.value = task.message;
    taskProgress.value = task.progress;
    if (task.status === "success") {
      completedWatchedTaskIds.add(taskId);
      if (watchedTaskId === taskId) watchedTaskId = undefined;
      busy.value = false;
      if (task.taskType === "launch_game") {
        void taskFeed.refresh();
      }
      await refresh();
      if (isCurrent()) emit("refresh");
      return;
    }
    if (task.status === "failed" || task.status === "cancelled" || task.status === "interrupted") {
      completedWatchedTaskIds.add(taskId);
      if (watchedTaskId === taskId) watchedTaskId = undefined;
      busy.value = false;
      const failure = task.error || task.message || (task.status === "interrupted" ? "任务异常中断" : "操作失败");
      await refresh();
      if (isCurrent()) error.value = failure;
      return;
    }
    pollTimer = setTimeout(() => void watchTask(taskId, gameUid), TASK_POLL_FALLBACK_MS);
  } catch (reason) {
    if (!isCurrent()) return;
    if (watchedTaskId === taskId) watchedTaskId = undefined;
    busy.value = false;
    error.value = String(reason);
  }
}

/**
 * 会话可能在组件卸载期间仍在延续（用户离开详情页又回来）。刷新时若后端仍报告
 * runtime，就用它自带的 taskId 接回轮询，让「运行中」与退出后的提交进度重新可见。
 *
 * 已处理过的 taskId 记在 `watchedTaskId` 上不再重复接回，避免失败任务造成死循环。
 */
function reattachRuntimeTask() {
  const taskId = runtime.value?.taskId;
  if (!taskId || taskId === watchedTaskId || completedWatchedTaskIds.has(taskId)) return;
  void watchTask(taskId, props.game.gameUid);
}

/**
 * 后端推送「运行时状态变化」时的即时复核。
 *
 * 已在跟踪本场会话时直接复核任务进度（`watchTask` 会顺带刷新 runtime）；否则
 * 重新读一次 runtime —— 可能是别处（存档分析等）挂上的会话，也可能是会话结束。
 */
async function syncRuntimeFromEvent(gameUid: string) {
  if (gameUid !== props.game.gameUid) return;
  if (watchedTaskId) {
    await watchTask(watchedTaskId, gameUid);
    return;
  }
  try {
    const next = await getGameRuntime(gameUid);
    if (gameUid !== props.game.gameUid) return;
    runtime.value = next;
    reattachRuntimeTask();
  } catch {
    // 事件只是提示：读不到就交给兜底轮询，不打断页面。
  }
}

function handleRuntimeChanged(payload: { gameUid?: string } | undefined) {
  if (!payload?.gameUid) return;
  void syncRuntimeFromEvent(payload.gameUid);
}

/**
 * 后端推送「任务变化」时的即时复核。
 *
 * 匹配规则刻意收紧：
 * - 正在跟踪某场会话时，**只认任务 ID 相符**的变化。光看 `gameUid` 会把「游戏退出
 *   后的自动云同步」也算进来——那是一条独立任务，让它触发本场会话的复核，会导致
 *   错误地重读一个早已结束的任务、并连带整页刷新。
 * - 尚未跟踪任务时，才退回按 `gameUid` 判断：可能是本游戏刚被（从库页启动后）
 *   挂上会话，需要复核一次 runtime 决定是否接回。
 *
 * 短窗口合并连续事件：存档提交阶段进度会连续推进，后端已按 2% 粒度节流，这里
 * 再合并一次，避免把节流后的多次变化放大成多次 IPC。
 */
function handleTaskChanged(payload: { taskId?: string; gameUid?: string } | undefined) {
  if (!payload) return;
  if (watchedTaskId) {
    if (payload.taskId !== watchedTaskId) return;
  } else if (payload.gameUid !== props.game.gameUid) {
    return;
  }
  if (taskEventTimer) clearTimeout(taskEventTimer);
  taskEventTimer = setTimeout(() => {
    taskEventTimer = undefined;
    if (watchedTaskId) void watchTask(watchedTaskId, props.game.gameUid);
    else void syncRuntimeFromEvent(props.game.gameUid);
  }, TASK_EVENT_DEBOUNCE_MS);
}

async function restoreVersion(version: SaveVersionSummary) {
  if (exclusiveBusy.value || runtime.value) return;
  busy.value = true;
  error.value = "";
  message.value = "准备恢复保存版本";
  try {
    await watchTask(await restoreSaveVersion(props.game.gameUid, version.versionId));
  } catch (reason) {
    busy.value = false;
    error.value = String(reason);
  }
}

async function deleteVersion(version: SaveVersionSummary) {
  if (exclusiveBusy.value || runtime.value) return;
  if (!(await confirmAction("删除后将无法从这个版本恢复，确定继续吗？"))) return;
  busy.value = true;
  error.value = "";
  message.value = "准备删除保存版本";
  try {
    await watchTask(await deleteSaveVersion(props.game.gameUid, version.versionId));
  } catch (reason) {
    busy.value = false;
    error.value = String(reason);
  }
}

async function pruneVersions() {
  if (exclusiveBusy.value || runtime.value) return;
  if (!(await confirmAction(`仅保留最近 ${keepVersions.value} 个版本，确定清理旧版本吗？`))) return;
  busy.value = true;
  error.value = "";
  message.value = "准备清理旧保存版本";
  try {
    await watchTask(await pruneSaveVersions(props.game.gameUid, keepVersions.value));
  } catch (reason) {
    busy.value = false;
    error.value = String(reason);
  }
}

async function changeKeepVersions(newLimit: number) {
  if (!saveProtectionEnabled.value || exclusiveBusy.value || runtime.value) return;
  keepVersions.value = newLimit;
  try {
    await updateSaveProfileKeepVersions(props.game.gameUid, newLimit);
    await refresh();
  } catch (reason) {
    error.value = String(reason);
  }
}

async function updateBody() {
  if (bodyActionBlocked.value || (!needsGameBody.value && !precheck.value?.bodyDirectoryExists)) return;
  const repairing = needsGameBody.value;
  const gameUid = props.game.gameUid;
  selectingBodyFolder.value = true;
  try {
    const selected = await open({ directory: true, multiple: false });
    if (typeof selected !== "string" || detailListenersDisposed) return;
    const copyMessage = precheck.value?.bodyDirectoryExists
      ? "所选文件夹将替换库中现有的本体，保留这条游戏记录。"
      : "所选文件夹将复制到游戏库，并关联到当前游戏记录。";
    const executable = props.game.launch.executableRelativePath;
    const confirmMsg = repairing
      ? copyMessage + "\n\n所选文件夹中须包含启动程序 " + executable + "。确定添加吗？"
      : "新版游戏文件夹会覆盖当前受管游戏本体。当前存档会先保护，确定开始更新吗？";
    if (!(await confirmAction(confirmMsg)) || detailListenersDisposed || gameUid !== props.game.gameUid ||
      exclusiveBusy.value || runtime.value || repairing !== needsGameBody.value) return;
    busy.value = true;
    error.value = "";
    message.value = repairing ? "准备添加游戏本体" : "准备更新游戏本体";
    await watchTask(await updateGameBody(gameUid, selected), gameUid);
  } catch (reason) {
    busy.value = false;
    error.value = String(reason);
  } finally {
    selectingBodyFolder.value = false;
  }
}

async function packageBody() {
  if (!canPackageBody.value) return;
  if (!(await confirmAction("将当前受管游戏本体压缩为 ZIP，并保存到本地缓存，确定继续吗？"))) return;
  if (!canPackageBody.value) return;
  await bodyPackageTransfer.start(() => packageGameBody(props.game.gameUid));
}

async function uninstallBody() {
  if (exclusiveBusy.value || runtime.value || !precheck.value?.bodyDirectoryExists) return;
  if (!(await confirmAction("将删除本地游戏本体及该游戏的所有本地 ZIP 缓存，未上传的 ZIP 也会删除。存档版本、游戏设置和云端版本不受影响。确定卸载吗？"))) return;
  busy.value = true;
  error.value = "";
  message.value = "准备卸载游戏本体";
  try {
    await watchTask(await uninstallGameBody(props.game.gameUid));
  } catch (reason) {
    busy.value = false;
    error.value = String(reason);
  }
}

async function removeFromLibrary() {
  if (exclusiveBusy.value || runtime.value) return;
  if (!(await confirmAction(`确定要从游戏库中彻底删除《${props.game.displayName}》吗？\n\n此操作将删除该游戏在 GameSaver 中的所有记录、保护配置及受管文件，无法撤销。`))) return;
  busy.value = true;
  error.value = "";
  message.value = "正在从库中彻底删除游戏";
  try {
    await removeGameFromLibrary(props.game.gameUid);
    emit("refresh");
    emit("back");
  } catch (reason) {
    busy.value = false;
    error.value = String(reason);
  }
}

async function deleteBodyPackage(version: GameBodyVersion) {
  if (exclusiveBusy.value || runtime.value || !version.packagePath) return;
  if (!(await confirmAction("仅删除本机 ZIP，不影响游戏本体、存档或云端包。确定继续吗？"))) return;
  busy.value = true;
  error.value = "";
  message.value = "准备删除本地本体包";
  try {
    await watchTask(await deleteGameBodyPackage(props.game.gameUid, version.versionId));
  } catch (reason) {
    busy.value = false;
    error.value = String(reason);
  }
}

async function uploadBody(version: GameBodyVersion) {
  if (exclusiveBusy.value || runtime.value || !version.packagePath || !baiduReady()) return;
  if (!(await confirmAction("将此版本的游戏本体 ZIP 上传到百度网盘，确定继续吗？"))) return;
  busy.value = true;
  error.value = "";
  message.value = "准备上传游戏本体包";
  try {
    await watchTask(await uploadGameBodyPackage(props.game.gameUid, version.versionId));
  } catch (reason) {
    busy.value = false;
    error.value = String(reason);
  }
}

function bodyUploadLabel(version: GameBodyVersion): string {
  if (version.uploadStatus === "synced") {
    return "已上传";
  }
  if (version.uploadStatus === "failed") {
    return "上传失败";
  }
  if (version.uploadStatus === "syncing") return "上传中";
  if (version.uploadStatus === "manifest_pending") return "清单待修复";
  return "未上传";
}

function baiduReady(): boolean {
  return !!baiduConfig.value?.configured && !!baiduStatus.value?.authorized && !baiduStatus.value.expired && !baiduStatus.value.refreshError;
}

function baiduLabel(): string {
  if (cloudConnectionLoading.value) return "正在读取连接状态";
  if (!baiduConfig.value?.configured) return "未配置";
  if (!baiduStatus.value?.authorized) return "未授权";
  if (baiduStatus.value.refreshError) return "授权需要确认";
  return baiduStatus.value.expired ? "授权已过期" : "已连接";
}

function baiduActionLabel(): string {
  if (!baiduConfig.value?.configured) return "去配置百度网盘";
  if (!baiduStatus.value?.authorized || baiduStatus.value.expired || baiduStatus.value.refreshError) return "去重新授权";
  return "打开百度设置";
}

function stopPolling() {
  if (pollTimer) clearTimeout(pollTimer);
  pollTimer = undefined;
  if (taskEventTimer) clearTimeout(taskEventTimer);
  taskEventTimer = undefined;
}

function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  if (bytes < 1024 * 1024 * 1024) return `${(bytes / 1024 / 1024).toFixed(1)} MB`;
  return `${(bytes / 1024 / 1024 / 1024).toFixed(1)} GB`;
}

function formatDate(value: string): string {
  const timestamp = Number(value);
  const date = Number.isFinite(timestamp) ? new Date(timestamp * 1000) : new Date(value);
  return Number.isNaN(date.getTime()) ? value : date.toLocaleString();
}

function runtimeLabel(status: GameRuntime["status"]): string {
  if (status === "launching") return "正在启动";
  if (status === "running") return "运行中";
  return "正在保护存档";
}

function chooseCover() {
  if (exclusiveBusy.value || coverSaving.value || coverLoading.value || coverCapturePending.value || coverCaptureLoadingId) return;
  coverInput.value?.click();
}

function coverExtension(file: File): string | null {
  const extension = file.name.split(".").pop()?.toLowerCase();
  if (file.type === "image/png" || extension === "png") return "png";
  if (file.type === "image/webp" || extension === "webp") return "webp";
  if (file.type === "image/jpeg" || extension === "jpg" || extension === "jpeg") return "jpg";
  return null;
}

async function handleCoverSelected(event: Event) {
  const input = event.target as HTMLInputElement;
  const file = input.files?.[0];
  input.value = "";
  if (!file) return;
  await openCoverFile(file);
}

function showCoverError(message: string) {
  coverError.value = message;
  if (!coverEditorOpen.value) error.value = message;
}

function invalidateCoverLoad() {
  coverLoadToken++;
  const cancel = cancelCoverLoad;
  cancelCoverLoad = undefined;
  cancel?.();
  coverLoading.value = false;
}

function discardCoverCapture(captureId: string) {
  void discardGameCoverCapture(captureId).catch((reason) => {
    console.error("清理封面截图会话失败", reason);
  });
}

async function openCoverFile(file: File): Promise<boolean> {
  if (detailListenersDisposed || coverSaving.value) return false;
  invalidateCoverLoad();
  if (file.size > 32 * 1024 * 1024) {
    showCoverError("封面图片不能超过 32 MB");
    return false;
  }
  const extension = coverExtension(file);
  if (!extension) {
    showCoverError("只支持 JPG、PNG 或 WebP 图片");
    return false;
  }
  const token = coverLoadToken;
  const objectUrl = URL.createObjectURL(file);
  const image = new Image();
  coverLoading.value = true;
  coverError.value = "";
  return new Promise<boolean>((resolve) => {
    let finished = false;
    const current = () => !detailListenersDisposed && token === coverLoadToken;
    const finish = (success: boolean) => {
      if (finished) return;
      finished = true;
      image.onload = null;
      image.onerror = null;
      if (!success) URL.revokeObjectURL(objectUrl);
      if (current()) {
        cancelCoverLoad = undefined;
        coverLoading.value = false;
      }
      resolve(success);
    };
    cancelCoverLoad = () => finish(false);
    image.onload = async () => {
      if (!current()) return finish(false);
      try {
        if (!image.naturalWidth || !image.naturalHeight || image.naturalWidth * image.naturalHeight > 64 * 1024 * 1024) {
          throw new Error("封面图片尺寸过大或无效");
        }
        const bytes = Array.from(new Uint8Array(await file.arrayBuffer()));
        if (!current()) return finish(false);
        releaseCoverSource();
        coverSourceUrl.value = objectUrl;
        coverImage.value = image;
        coverOriginalBytes.value = bytes;
        coverOriginalExtension.value = extension;
        coverZoom.value = 1;
        resetCoverPosition();
        coverError.value = "";
        error.value = "";
        coverEditorOpen.value = true;
        finish(true);
      } catch (reason) {
        if (current()) showCoverError(`读取封面失败：${String(reason)}`);
        finish(false);
      }
    };
    image.onerror = () => {
      if (current()) showCoverError("无法读取这张图片");
      finish(false);
    };
    image.src = objectUrl;
  });
}

async function beginCoverCapture() {
  if (detailListenersDisposed || coverSaving.value || coverLoading.value || coverCapturePending.value || coverCaptureLoadingId) return;
  const token = ++coverCaptureToken;
  coverCapturePending.value = true;
  try {
    coverError.value = "";
    error.value = "";
    const capture = await armGameCoverCapture(props.game.gameUid);
    if (detailListenersDisposed || token !== coverCaptureToken) {
      if (coverCaptureId.value !== capture.captureId) discardCoverCapture(capture.captureId);
      return;
    }
    if (coverCaptureId.value === capture.captureId && !coverCapturePending.value) return;
    coverCaptureId.value = capture.captureId;
    coverCaptureShortcut.value = capture.shortcut;
    coverCapturePending.value = true;
    message.value = `已准备截图，请切回游戏后按 ${capture.shortcut} 截取封面。`;
    try {
      await getCurrentWindow().minimize();
      if (detailListenersDisposed || token !== coverCaptureToken) return;
      message.value = `GameSaver 已最小化，请切回游戏后按 ${capture.shortcut} 截取封面。`;
    } catch (reason) {
      if (!detailListenersDisposed && token === coverCaptureToken) error.value = `GameSaver 未能自动最小化，请手动切回游戏后按 ${capture.shortcut} 截取封面：${String(reason)}`;
    }
  } catch (reason) {
    if (!detailListenersDisposed && token === coverCaptureToken) {
      coverCapturePending.value = false;
      error.value = `启动封面截图失败：${String(reason)}`;
    }
  }
}

async function handleCoverCaptureReady(payload: { captureId: string; gameUid: string }) {
  if (detailListenersDisposed || payload.gameUid !== props.game.gameUid) return;
  if (coverCaptureId.value && payload.captureId !== coverCaptureId.value) return;
  emit("captureHandled", payload.captureId);
  if (coverCaptureLoadingId === payload.captureId || (coverCaptureId.value === payload.captureId && coverEditorOpen.value)) return;
  if (coverSaving.value) {
    discardCoverCapture(payload.captureId);
    return;
  }
  if (!coverCaptureId.value) {
    coverCaptureId.value = payload.captureId;
    coverCaptureShortcut.value = "Ctrl + Alt + S";
  }
  coverCapturePending.value = false;
  coverCaptureLoadingId = payload.captureId;
  const token = ++coverCaptureToken;
  const current = () => !detailListenersDisposed && token === coverCaptureToken && coverCaptureId.value === payload.captureId;
  message.value = "正在载入游戏截图...";
  try {
    const response = await fetch(getGameCoverCaptureUrl(payload.captureId));
    if (!current()) return;
    if (!response.ok) throw new Error("临时截图不可用");
    const image = new File([await response.blob()], "game-capture.png", { type: "image/png" });
    if (!current()) return;
    const loaded = await openCoverFile(image);
    if (!current()) return;
    if (!loaded) throw new Error(coverError.value || "截图图片未能载入");
    message.value = "已截取游戏画面，请调整裁剪范围后保存。";
  } catch (reason) {
    if (!current()) return;
    error.value = `读取游戏截图失败：${String(reason)}`;
    discardCoverCapture(payload.captureId);
    coverCaptureId.value = "";
    coverCaptureShortcut.value = "";
  } finally {
    if (coverCaptureLoadingId === payload.captureId) coverCaptureLoadingId = "";
  }
}

function handleCoverCaptureFailed(payload: { captureId: string; gameUid: string; message: string }) {
  if (detailListenersDisposed || payload.gameUid !== props.game.gameUid) return;
  if (coverCaptureId.value && payload.captureId !== coverCaptureId.value) return;
  coverCapturePending.value = false;
  coverCaptureId.value = "";
  coverCaptureShortcut.value = "";
  error.value = `截取游戏画面失败：${payload.message}`;
}

function coverGeometry() {
  const image = coverImage.value;
  if (!image || !image.naturalWidth || !image.naturalHeight) return { width: COVER_STAGE_WIDTH, height: COVER_STAGE_HEIGHT };
  const scale = Math.max(COVER_STAGE_WIDTH / image.naturalWidth, COVER_STAGE_HEIGHT / image.naturalHeight) * coverZoom.value;
  return { width: image.naturalWidth * scale, height: image.naturalHeight * scale };
}

function clampCoverPosition() {
  const geometry = coverGeometry();
  const minimumX = Math.min(0, COVER_STAGE_WIDTH - geometry.width);
  const minimumY = Math.min(0, COVER_STAGE_HEIGHT - geometry.height);
  coverOffsetX.value = Math.min(0, Math.max(minimumX, coverOffsetX.value));
  coverOffsetY.value = Math.min(0, Math.max(minimumY, coverOffsetY.value));
}

function resetCoverPosition() {
  const geometry = coverGeometry();
  coverOffsetX.value = (COVER_STAGE_WIDTH - geometry.width) / 2;
  coverOffsetY.value = (COVER_STAGE_HEIGHT - geometry.height) / 2;
}

function beginCoverDrag(event: PointerEvent) {
  if (coverSaving.value) return;
  coverDragging.value = true;
  coverPointerX = event.clientX;
  coverPointerY = event.clientY;
  (event.currentTarget as HTMLElement).setPointerCapture(event.pointerId);
}

function moveCoverDrag(event: PointerEvent) {
  if (coverSaving.value || !coverDragging.value) return;
  const stage = event.currentTarget as HTMLElement;
  const scale = COVER_STAGE_WIDTH / stage.clientWidth;
  coverOffsetX.value += (event.clientX - coverPointerX) * scale;
  coverOffsetY.value += (event.clientY - coverPointerY) * scale;
  coverPointerX = event.clientX;
  coverPointerY = event.clientY;
  clampCoverPosition();
}

function endCoverDrag() {
  coverDragging.value = false;
}

function releaseCoverSource() {
  if (coverSourceUrl.value) URL.revokeObjectURL(coverSourceUrl.value);
  coverSourceUrl.value = "";
  coverImage.value = null;
}

function dismissCoverEditor() {
  invalidateCoverLoad();
  coverCaptureToken++;
  const captureId = coverCaptureId.value;
  coverCaptureId.value = "";
  coverCaptureShortcut.value = "";
  if (captureId) discardCoverCapture(captureId);
  coverCapturePending.value = false;
  coverCaptureLoadingId = "";
  coverDragging.value = false;
  coverEditorOpen.value = false;
  coverOriginalBytes.value = [];
  coverError.value = "";
  releaseCoverSource();
}

function closeCoverEditor() {
  if (coverSaving.value) return;
  dismissCoverEditor();
}

async function saveCover() {
  const image = coverImage.value;
  if (detailListenersDisposed || !image || !coverOriginalBytes.value.length || coverSaving.value || coverLoading.value) return;
  coverSaving.value = true;
  coverDragging.value = false;
  const originalBytes = coverOriginalBytes.value;
  const extension = coverOriginalExtension.value;
  const gameUid = props.game.gameUid;
  const geometry = coverGeometry();
  const position: CoverPosition = { offsetXMilli: Math.round(coverOffsetX.value * 1000), offsetYMilli: Math.round(coverOffsetY.value * 1000), zoomMilli: Math.round(coverZoom.value * 1000) };
  const crop: CoverCrop = { aspectWidth: 16, aspectHeight: 9, outputWidth: 1280, outputHeight: 720 };
  coverError.value = "";
  try {
    const canvas = document.createElement("canvas");
    canvas.width = 1280;
    canvas.height = 720;
    const context = canvas.getContext("2d");
    if (!context) throw new Error("当前环境无法生成封面预览");
    context.fillStyle = "#202a38";
    context.fillRect(0, 0, canvas.width, canvas.height);
    context.drawImage(image, position.offsetXMilli / 500, position.offsetYMilli / 500, geometry.width * 2, geometry.height * 2);
    const displayBlob = await new Promise<Blob | null>((resolve) => canvas.toBlob(resolve, "image/jpeg", 0.9));
    if (detailListenersDisposed) return;
    if (!displayBlob) throw new Error("生成展示封面失败");
    const displayBytes = Array.from(new Uint8Array(await displayBlob.arrayBuffer()));
    if (detailListenersDisposed) return;
    await saveGameCover(gameUid, originalBytes, displayBytes, extension, crop, position);
    if (detailListenersDisposed) return;
    coverDisplayUrl.value = getGameCoverUrl(gameUid, Date.now());
    invalidateLocalStorageCaches();
    dismissCoverEditor();
    emit("refresh");
  } catch (reason) {
    if (!detailListenersDisposed) showCoverError(String(reason));
  } finally {
    coverSaving.value = false;
  }
}

function loadCover() {
  if (props.coverUrl) {
    coverDisplayUrl.value = props.coverUrl;
    return;
  }
  if (props.game.cover) {
    coverDisplayUrl.value = getGameCoverUrl(props.game.gameUid, Date.now());
    return;
  }
  // 两个来源都没有时必须显式清空：否则上一张封面会留在 ref 里，显示成新游戏的封面。
  coverDisplayUrl.value = "";
}

watch(() => props.coverUrl, (value) => {
  if (value) coverDisplayUrl.value = value;
});

watch(() => props.initialError, (value) => {
  if (value) error.value = value;
});

watch(() => props.initialOpenCloudDrawer, (open) => {
  if (open) void openCloudSaveDrawer();
});

watch(() => props.cloudDrawerRequestKey, (key) => {
  if (key && key > 0) void openCloudSaveDrawer();
});

// 这里原先有一个 watch(() => props.game.gameUid) 用来在切换游戏时手工清理上一场的
// 会话跟踪、进度与消息。父级现在用 :key="gameUid" 渲染本组件，切换游戏会直接重建
// 实例，局部状态天然是新局，该 watcher 再也不会触发。保留这段说明是因为**不要**
// 再退回逐项手工清理：此前它总是漏掉一两项（封面、保留数都曾残留到下一个游戏）。

watch(coverZoom, clampCoverPosition);

const seenTerminalCloudSyncIds = new Set<string>();
let cloudSyncTaskBaselineCaptured = false;

function isTerminalTaskStatus(status: string): boolean {
  return status === "success" || status === "failed" || status === "cancelled" || status === "interrupted";
}

function captureCloudSyncTaskBaseline(tasks: typeof taskFeed.tasks.value) {
  for (const entry of tasks) {
    if (
      entry.gameUid === props.game.gameUid &&
      (entry.taskType === "sync_cloud_save" || entry.taskType === "restore_cloud_save") &&
      isTerminalTaskStatus(entry.status)
    ) {
      seenTerminalCloudSyncIds.add(entry.taskId);
    }
  }
  cloudSyncTaskBaselineCaptured = true;
}

if (taskFeed.tasks.value.length > 0) {
  captureCloudSyncTaskBaseline(taskFeed.tasks.value);
}

watch(taskFeed.tasks, (tasks) => {
  if (detailListenersDisposed) return;
  if (!cloudSyncTaskBaselineCaptured) {
    captureCloudSyncTaskBaseline(tasks);
    return;
  }
  let newlyCompletedCloudTask = false;
  let newlySucceededCloudTask = false;
  let newlySucceededUpload = false;
  let newlyFailedUploadError = "";
  for (const entry of tasks) {
    if (
      entry.gameUid !== props.game.gameUid ||
      (entry.taskType !== "sync_cloud_save" && entry.taskType !== "restore_cloud_save") ||
      !isTerminalTaskStatus(entry.status)
    ) {
      continue;
    }
    if (seenTerminalCloudSyncIds.has(entry.taskId)) continue;
    seenTerminalCloudSyncIds.add(entry.taskId);
    newlyCompletedCloudTask = true;
    if (entry.status === "success") {
      newlySucceededCloudTask = true;
      if (entry.taskType === "sync_cloud_save") newlySucceededUpload = true;
    } else if (
      entry.taskType === "sync_cloud_save" &&
      (entry.status === "failed" || entry.status === "interrupted")
    ) {
      newlyFailedUploadError = entry.error || entry.message || "云端存档同步失败";
    }
  }
  if (!newlyCompletedCloudTask) return;
  if (newlyFailedUploadError) {
    saveUploadTransfer.failure.value = newlyFailedUploadError;
    showToast(`云端存档同步失败：${newlyFailedUploadError}`, { kind: "warning" });
  } else if (newlySucceededUpload) {
    saveUploadTransfer.failure.value = "";
  }
  invalidateCloudCaches();
  void refresh(true).then(() => {
    if (!detailListenersDisposed && newlySucceededCloudTask) emit("refresh");
  });
});

function trackDetailTransfer(taskType: "package_game_body" | "sync_cloud_save", label: string) {
  const taskId = ref<string>();
  const submitting = ref(false);
  const failure = ref("");
  const task = computed(() => taskFeed.tasks.value.find((entry) =>
    entry.gameUid === props.game.gameUid &&
    entry.taskType === taskType &&
    (taskId.value ? entry.taskId === taskId.value : entry.status === "pending" || entry.status === "running"),
  ));
  const active = computed(() => submitting.value || !!taskId.value || !!task.value);

  watch(task, async (entry, previous) => {
    if (!entry && (!previous || previous.taskId !== taskId.value)) return;
    if (entry?.status === "pending" || entry?.status === "running") {
      taskId.value = entry.taskId;
      failure.value = "";
      return;
    }
    const finishedId = entry?.taskId ?? taskId.value;
    taskId.value = undefined;
    if (entry && entry.status !== "success") failure.value = entry.error || entry.message;
    if (taskType === "sync_cloud_save") {
      if (finishedId) seenTerminalCloudSyncIds.add(finishedId);
      invalidateCloudCaches();
    }
    await refresh(true);
    if (!detailListenersDisposed && entry?.status === "success") emit("refresh");
  });
  if (task.value) taskId.value = task.value.taskId;

  async function start(submit: () => Promise<string>) {
    if (detailListenersDisposed || active.value) return;
    submitting.value = true;
    failure.value = "";
    try {
      const startedId = await submit();
      if (detailListenersDisposed) return;
      taskId.value = startedId;
      void taskFeed.refresh();
    } catch (reason) {
      if (!detailListenersDisposed) failure.value = String(reason);
    } finally {
      submitting.value = false;
    }
  }

  return { active, task, failure, label, start };
}

function handleDetailKeydown(event: KeyboardEvent) {
  if (event.key !== "Escape") return;
  if (manageMenuOpen.value) {
    manageMenuOpen.value = false;
    event.preventDefault();
  } else if (cloudSaveDrawerOpen.value) {
    cloudSaveDrawerOpen.value = false;
    event.preventDefault();
  } else if (coverEditorOpen.value) {
    closeCoverEditor();
    event.preventDefault();
  }
}

onMounted(() => {
  window.addEventListener("keydown", handleDetailKeydown);
  void refresh(false);
  void taskFeed.refresh().finally(() => {
    if (!detailListenersDisposed && !cloudSyncTaskBaselineCaptured) {
      captureCloudSyncTaskBaseline(taskFeed.tasks.value);
    }
  });
  void loadCover();
  void listen<{ captureId: string; gameUid: string }>("cover-capture-ready", (event) => {
    void handleCoverCaptureReady(event.payload);
  }).then((unlisten) => {
    if (detailListenersDisposed) unlisten();
    else stopCoverCaptureReady = unlisten;
  });
  void listen<{ captureId: string; gameUid: string; message: string }>("cover-capture-failed", (event) => {
    handleCoverCaptureFailed(event.payload);
  }).then((unlisten) => {
    if (detailListenersDisposed) unlisten();
    else stopCoverCaptureFailed = unlisten;
  });
  // 会话状态改由后端推送驱动，轮询退化为 5s 兜底。
  void listen<{ gameUid?: string }>("runtime-changed", (event) => {
    handleRuntimeChanged(event.payload);
  }).then((unlisten) => {
    if (detailListenersDisposed) unlisten();
    else stopRuntimeChanged = unlisten;
  });
  void listen<{ taskId?: string; gameUid?: string }>("task-changed", (event) => {
    handleTaskChanged(event.payload);
  }).then((unlisten) => {
    if (detailListenersDisposed) unlisten();
    else stopTaskChanged = unlisten;
  });
  if (props.pendingCoverCapture) {
    void handleCoverCaptureReady(props.pendingCoverCapture);
  }
});
onUnmounted(() => {
  detailListenersDisposed = true;
  window.removeEventListener("keydown", handleDetailKeydown);
  refreshGeneration++;
  cloudOverviewGeneration++;
  cloudOverviewPromise = null;
  taskFeed.release();
  stopCoverCaptureReady?.();
  stopCoverCaptureFailed?.();
  stopRuntimeChanged?.();
  stopTaskChanged?.();
  dismissCoverEditor();
  stopPolling();
});
</script>

<template>
  <section class="steam-detail-page page-enter">
    <div v-if="error && !precheck" class="state-panel error-state">
      <AlertTriangle :size="25" />
      <strong>读取游戏状态失败</strong>
      <p>{{ error }}</p>
      <div class="detail-body-actions">
        <button type="button" @click="emit('back')">返回</button>
        <button class="primary-button" type="button" @click="refresh(true)">重试</button>
      </div>
    </div>

    <template v-else>
      <section class="steam-hero">
        <div class="steam-hero-bg" aria-hidden="true">
          <div v-if="coverDisplayUrl" class="steam-hero-backdrop" :style="{ backgroundImage: `url(${coverDisplayUrl})` }"></div>
          <div class="steam-hero-scrim"></div>
        </div>

        <div class="steam-hero-inner">
          <div class="steam-hero-cover" :class="{ 'always-show-actions': !coverDisplayUrl || coverCapturePending }">
            <img v-if="coverDisplayUrl" :src="coverDisplayUrl" :alt="`${game.displayName} 封面`" />
            <Gamepad2 v-else :size="44" />
            <div class="cover-actions">
              <button class="cover-edit-button" type="button" :disabled="coverSaving || coverLoading || coverCapturePending" title="隐藏 GameSaver 后，按 Ctrl + Alt + S 截取当前游戏画面" @click="beginCoverCapture">
                <Camera :size="14" />{{ coverCapturePending ? "等待截图" : "截图封面" }}
              </button>
              <button class="cover-edit-button" type="button" :disabled="exclusiveBusy || coverSaving || coverLoading || coverCapturePending" title="上传并调整游戏封面" @click="chooseCover">
                <ImagePlus :size="14" />{{ coverLoading ? "读取中" : (coverDisplayUrl ? "更换封面" : "上传封面") }}
              </button>
            </div>
            <span v-if="coverCapturePending" class="cover-capture-hint">{{ coverCaptureShortcut }}</span>
            <input ref="coverInput" class="visually-hidden" type="file" accept="image/jpeg,image/png,image/webp" @change="handleCoverSelected" />
          </div>

          <div class="steam-hero-main">
            <div class="steam-hero-top">
              <div class="steam-hero-status-group">
                <span v-if="runtime" class="hero-pill hero-pill-running"><i></i>{{ runtimeLabel(runtime.status) }}</span>
                <span v-else-if="precheck ? precheck.canLaunch : gameStatusLabel(game) === '可启动'" class="hero-pill hero-pill-ready">可启动</span>
                <span v-else class="hero-pill hero-pill-warn">{{ precheck ? "需要处理" : gameStatusLabel(game) }}</span>
                <span v-if="game.lifecycle === 'active' && !saveProtectionEnabled && precheck" class="hero-pill hero-pill-warn">未启用存档保护</span>
              </div>

              <div class="steam-hero-top-actions">
                <button class="hero-ghost-btn" type="button" title="返回游戏库主页" @click="emit('back')">
                  <ArrowLeft :size="14" /><span>主页</span>
                </button>
                <button class="hero-ghost-btn" type="button" title="刷新游戏状态" aria-label="刷新游戏状态" :disabled="loading || busy" @click="refresh(true)">
                  <RefreshCw :size="14" :class="{ spin: loading }" />
                </button>
              </div>
            </div>

            <div v-if="renaming" class="detail-rename-form">
              <input
                ref="nameInputRef"
                v-model="editingName"
                type="text"
                class="detail-rename-input"
                maxlength="100"
                placeholder="输入游戏名称"
                :disabled="renameSaving"
                @keydown.enter.prevent="submitRename"
                @keydown.escape.prevent="cancelRename"
              />
              <button class="icon-button detail-rename-action confirm" type="button" title="保存名称 (Enter)" aria-label="保存名称" :disabled="renameSaving" @click="submitRename">
                <Check :size="16" />
              </button>
              <button class="icon-button detail-rename-action cancel" type="button" title="取消 (Esc)" aria-label="取消修改" :disabled="renameSaving" @click="cancelRename">
                <X :size="16" />
              </button>
            </div>
            <div v-else class="steam-hero-title-row">
              <h1 :title="`游戏名称：${game.displayName}`">{{ game.displayName }}</h1>
              <button class="icon-button inline-rename-button" type="button" title="修改游戏名称" aria-label="修改游戏名称" :disabled="exclusiveBusy || !!runtime" @click="startRename">
                <Pencil :size="15" />
              </button>
            </div>
            <p v-if="renameError" class="detail-rename-error">{{ renameError }}</p>
            <p v-else-if="showHeroSubtitle" class="steam-hero-subtitle">{{ heroTitle }} · {{ heroDescription }}</p>
          </div>
        </div>

        <div class="steam-action-bar">
          <div class="steam-action-left">
            <div v-if="needsGameBody" class="detail-body-actions">
              <button class="steam-play-cta is-secondary-cta" type="button" :disabled="bodyActionBlocked" @click="emit('findInStore')">
                <CloudDownload :size="18" /><span>从商店下载</span>
              </button>
              <button class="secondary-button" type="button" :disabled="bodyActionBlocked" @click="updateBody">
                <FolderOpen :size="16" /><span>添加游戏本体</span>
              </button>
            </div>
            <button v-else-if="game.lifecycle === 'pending_setup'" class="steam-play-cta is-secondary-cta" type="button" :disabled="exclusiveBusy" @click="emit('resumeSetup')">
              <ShieldCheck :size="18" /><span>继续完成设置</span>
            </button>
            <button v-else class="steam-play-cta" :class="{ 'is-running': !!runtime }" type="button" :disabled="launchButton.disabled" @click="start">
              <LoaderCircle v-if="launchButton.spinning" :size="18" class="spin" />
              <Play v-else :size="18" />
              <span>{{ launchButton.label }}</span>
            </button>

            <div class="steam-action-stats">
              <div class="steam-stat">
                <span class="steam-stat-label">存档保护</span>
                <span v-if="saveProtectionEnabled" class="steam-stat-value is-good">
                  <ShieldCheck :size="14" />{{ loading && !precheck ? "..." : versions.length }} 个版本
                </span>
                <button v-else-if="canConfigureSaveProtection" class="steam-stat-link" type="button" :disabled="exclusiveBusy || !!runtime || !precheck?.canLaunch" @click="configureSaveProtection">
                  <ShieldCheck :size="14" />立即启用保护
                </button>
                <span v-else class="steam-stat-value is-warn">未启用</span>
              </div>

              <div v-if="saveProtectionEnabled" class="steam-stat">
                <span class="steam-stat-label">云存档</span>
                <button v-if="baiduReady()" class="steam-stat-link" type="button" :disabled="busy || !!runtime" @click="openCloudSaveDrawer">
                  <Cloud :size="14" />{{ cloudSaveStatusText() }}
                </button>
                <button v-else-if="!cloudConnectionLoading" class="steam-stat-link" type="button" @click="emit('settings')">
                  <Cloud :size="14" />配置网盘
                </button>
                <span v-else class="steam-stat-value">检测中...</span>
              </div>
            </div>
          </div>

          <div class="steam-action-right">
            <button
              v-if="precheck?.bodyDirectoryExists"
              class="icon-button"
              type="button"
              title="在文件资源管理器中打开游戏本体目录"
              aria-label="打开本体目录"
              @click="openFolder(game.managedPath)"
            >
              <FolderOpen :size="16" />
            </button>

            <div class="manage-menu-wrap">
              <button
                class="icon-button"
                type="button"
                title="管理游戏本体与危险操作"
                aria-label="管理游戏"
                :aria-expanded="manageMenuOpen"
                @click="manageMenuOpen = !manageMenuOpen"
              >
                <Settings :size="16" />
              </button>
              <div v-if="manageMenuOpen" class="menu-backdrop" @click="manageMenuOpen = false"></div>
              <div v-if="manageMenuOpen" class="manage-menu-popover" role="menu">
                <template v-if="precheck?.bodyDirectoryExists">
                  <button v-if="!needsGameBody" class="manage-menu-item" type="button" role="menuitem" :disabled="bodyActionBlocked" @click="runManagedAction(updateBody)">
                    <FolderOpen :size="15" /><span>更新游戏本体</span>
                  </button>
                  <button class="manage-menu-item" type="button" role="menuitem" :disabled="!canPackageBody" @click="runManagedAction(packageBody)">
                    <Archive :size="15" /><span>创建本体 ZIP 包</span>
                  </button>
                  <button class="manage-menu-item" type="button" role="menuitem" @click="runManagedAction(() => openFolder(game.managedPath))">
                    <Folder :size="15" /><span>打开受管目录</span>
                  </button>
                  <div class="manage-menu-divider"></div>
                  <button class="manage-menu-item is-danger" type="button" role="menuitem" :disabled="exclusiveBusy || !!runtime" @click="runManagedAction(uninstallBody)">
                    <Trash2 :size="15" /><span>卸载游戏本体</span>
                  </button>
                </template>
                <button class="manage-menu-item is-danger" type="button" role="menuitem" :disabled="exclusiveBusy || !!runtime" @click="runManagedAction(removeFromLibrary)">
                  <Trash2 :size="15" /><span>彻底删除游戏</span>
                </button>
              </div>
            </div>
          </div>
        </div>
      </section>

      <div v-if="hasLaunchIssues" class="detail-issue-banner" role="alert">
        <AlertTriangle :size="17" class="detail-issue-icon" />
        <div class="detail-issue-copy">
          <strong>启动前需要处理</strong>
          <p v-if="precheck?.issues.length">{{ precheck.issues.join("；") }}</p>
          <p v-else>游戏本体目录或启动程序存在异常，请先检查并修复。</p>
        </div>
        <button class="secondary-button compact-button" type="button" @click="activeTab = 'body'">查看环境检查</button>
      </div>

      <div v-if="precheck?.executableExists && needsStoreUpload(game)" class="upload-reminder-card">
        <div class="upload-reminder-copy">
          <span class="store-upload-badge">待上传商店</span>
          <p v-if="hasPendingUploadedPackage">上传当前本地 ZIP 本体包后，云端商店才会提供这个版本。</p>
          <p v-else>创建本体包并上传后，云端商店才会提供这个版本。</p>
        </div>
        <button v-if="hasPendingUploadedPackage" class="secondary-button compact-button" type="button" @click="activeTab = 'body'">
          <Upload :size="14" />前往上传
        </button>
        <button v-else class="secondary-button compact-button" type="button" :disabled="!canPackageBody" @click="packageBody">
          <LoaderCircle v-if="bodyPackageTransfer.active.value" :size="14" class="spin" />
          <Archive v-else :size="14" />创建本体包
        </button>
      </div>

      <p v-if="error" class="error-message" role="alert">{{ error }}</p>
      <div v-if="busy" class="task-progress">
        <div class="task-progress-heading"><strong>{{ message || "正在处理" }}</strong><span>{{ taskProgress }}%</span></div>
        <div class="progress-track"><span :style="{ width: `${taskProgress}%` }"></span></div>
      </div>
      <template v-for="transfer in [bodyPackageTransfer, saveUploadTransfer]" :key="transfer.label">
        <div v-if="transfer.active.value" class="task-progress">
          <div class="task-progress-heading"><strong>{{ transfer.label }}</strong><span>{{ transfer.task.value?.progress ?? 0 }}%</span></div>
          <div class="progress-track"><span :style="{ width: `${transfer.task.value?.progress ?? 0}%` }"></span></div>
          <small class="detail-muted">{{ transfer.task.value?.message || "正在准备..." }}</small>
        </div>
        <p v-if="transfer.failure.value" class="error-message" role="alert">{{ transfer.label }}：{{ transfer.failure.value }}</p>
      </template>

      <div class="detail-tabs-shell">
        <nav class="detail-tabs-bar" role="tablist" aria-label="游戏详情分区">
          <button
            class="detail-tab-btn"
            :class="{ active: activeTab === 'saves' }"
            type="button"
            role="tab"
            :aria-selected="activeTab === 'saves'"
            @click="activeTab = 'saves'"
          >
            <ShieldCheck :size="15" />
            <span>存档与云同步</span>
            <span v-if="versions.length > 0" class="detail-tab-badge">{{ versions.length }}</span>
          </button>
          <button
            class="detail-tab-btn"
            :class="{ active: activeTab === 'scopes' }"
            type="button"
            role="tab"
            :aria-selected="activeTab === 'scopes'"
            @click="activeTab = 'scopes'"
          >
            <Folder :size="15" />
            <span>存档目录与策略</span>
            <span v-if="saveProfile?.scopes?.length" class="detail-tab-badge">{{ saveProfile.scopes.length }}</span>
          </button>
          <button
            class="detail-tab-btn"
            :class="{ active: activeTab === 'body' }"
            type="button"
            role="tab"
            :aria-selected="activeTab === 'body'"
            @click="activeTab = 'body'"
          >
            <HardDrive :size="15" />
            <span>本体与环境</span>
            <span v-if="localZipCount > 0" class="detail-tab-badge">{{ localZipCount }}</span>
            <i v-if="hasLaunchIssues" class="detail-tab-dot" aria-hidden="true"></i>
          </button>
        </nav>

        <section v-if="activeTab === 'saves'" class="detail-section detail-tab-panel" role="tabpanel">
          <template v-if="saveProtectionEnabled">
            <div class="cloud-save-strip">
              <div class="cloud-save-strip-left">
                <Cloud :size="16" class="cloud-strip-icon" />
                <strong>云同步</strong>
                <span class="cloud-badge" :class="cloudSaveStatusBadgeClass()">{{ cloudSaveStatusText() }}</span>
                <small v-if="baiduReady() && cloudSaveStatus" class="cloud-strip-meta">
                  本地 {{ cloudSaveStatus.localVersionCount }} · 云端 {{ cloudSaveStatus.cloudVersionCount }}
                  <template v-if="cloudSaveStatus.latestCloudCreatedAt"> · 最新 {{ formatDate(cloudSaveStatus.latestCloudCreatedAt) }}</template>
                </small>
                <small v-else-if="cloudConnectionLoading" class="cloud-strip-meta">正在后台检查网盘连接...</small>
                <small v-else-if="!baiduReady()" class="cloud-strip-meta">授权百度网盘后即可跨设备同步</small>
                <small v-else-if="cloudSaveError" class="cloud-strip-meta">云端存档暂时无法读取</small>
              </div>
              <div v-if="baiduReady()" class="cloud-save-actions">
                <button class="secondary-button compact-button" type="button" :disabled="!canSyncLatest" title="立即与云端同步" @click="syncLatestSave"><RefreshCw :size="14" />同步最新</button>
                <button class="secondary-button compact-button" type="button" :disabled="busy || !!runtime" title="查看百度网盘上的所有历史存档" @click="openCloudSaveDrawer"><FolderOpen :size="14" />云端存档<template v-if="cloudSaveLoaded"> ({{ cloudSaveVersions.length }})</template></button>
              </div>
              <div v-else-if="!cloudConnectionLoading" class="cloud-save-actions">
                <button class="secondary-button compact-button" type="button" @click="emit('settings')">配置网盘</button>
              </div>
            </div>

            <div v-if="cloudSaveStatus?.localUncommittedChanges && !runtime" class="dirty-save-banner" role="status">
              <div class="dirty-save-banner-copy">
                <AlertTriangle :size="15" />
                <span>本地存档目录存在尚未备份的新改动（启动游戏前也会自动保护）。</span>
              </div>
              <button
                class="secondary-button compact-button"
                type="button"
                :disabled="backupBusy || exclusiveBusy || !!runtime"
                @click="backupCurrentSave"
              >
                <LoaderCircle v-if="backupBusy" :size="14" class="spin" />
                <ShieldCheck v-else :size="14" />
                <span>{{ backupBusy ? "备份中..." : "立即备份" }}</span>
              </button>
            </div>

            <div class="detail-panel-subhead">
              <div>
                <h2>本地保存版本</h2>
                <p>退出游戏后自动记录；恢复前会先保护当前进度。</p>
              </div>
              <button class="detail-subtle-link" type="button" @click="activeTab = 'scopes'">
                保留策略：最多 {{ keepVersions }} 个 · 管理
              </button>
            </div>

            <div v-if="loading && !precheck" class="timeline-empty">
              <span class="loader"></span>
              <p>正在载入保存历史...</p>
            </div>
            <div v-else-if="!versions.length" class="timeline-empty">
              <ShieldCheck :size="22" />
              <p>还没有保存版本。启动游戏并正常退出一次后，GameSaver 会自动在这里记录。</p>
            </div>
            <div v-else class="version-list">
              <article v-for="(version, index) in versions" :key="version.versionId" class="version-row" :class="{ 'is-current': version.isCurrent }">
                <div class="version-icon"><Clock3 :size="17" /></div>
                <div class="version-copy"><strong>{{ version.isCurrent ? "当前本地版本" : (index === 0 ? "最近创建的版本" : "保存版本") }}</strong><span>{{ formatDate(version.createdAt) }}</span></div>
                <div class="version-meta"><strong>{{ version.fileCount }} 个文件</strong><span>{{ formatBytes(version.totalBytes) }}</span></div>
                <div class="version-actions">
                  <button class="secondary-button compact-button" type="button" :disabled="!canUploadSave" title="上传这个保存版本到百度网盘" @click="uploadSave(version)"><CloudUpload :size="15" />上传</button>
                  <button class="secondary-button compact-button" type="button" :disabled="exclusiveBusy || !!runtime" title="恢复这个保存版本" @click="restoreVersion(version)"><RotateCcw :size="15" />恢复</button>
                  <button class="icon-button danger-button" type="button" :disabled="exclusiveBusy || !!runtime || version.isCurrent" :title="version.isCurrent ? '当前本地版本不能直接删除，请先恢复其他版本' : '删除这个保存版本'" :aria-label="`删除 ${formatDate(version.createdAt)} 保存版本`" @click="deleteVersion(version)"><Trash2 :size="15" /></button>
                </div>
              </article>
            </div>
          </template>

          <div v-else class="detail-unprotected-state">
            <div class="empty-icon"><ShieldCheck :size="26" /></div>
            <strong>尚未启用存档保护</strong>
            <p>现在可以正常游玩，但 GameSaver 不会自动记录保存版本或同步到百度网盘。</p>
            <button v-if="canConfigureSaveProtection" class="primary-button" type="button" :disabled="exclusiveBusy || !!runtime || !precheck?.canLaunch" @click="configureSaveProtection">
              <ShieldCheck :size="16" />立即设置存档保护
            </button>
          </div>
        </section>

        <section v-else-if="activeTab === 'scopes'" class="detail-section detail-tab-panel" role="tabpanel">
          <div class="detail-panel-subhead">
            <div>
              <h2>受保护的存档目录</h2>
              <p>每次退出游戏时，GameSaver 会对以下目录中的存档文件生成版本快照。</p>
            </div>
            <button v-if="canConfigureSaveProtection" class="secondary-button compact-button" type="button" :disabled="exclusiveBusy || !!runtime || !precheck?.canLaunch" @click="configureSaveProtection">
              <ShieldCheck :size="14" />设置存档保护
            </button>
          </div>

          <div v-if="saveProfile?.scopes?.length" class="detail-scopes-list">
            <div v-for="(scope, scopeIndex) in saveProfile.scopes" :key="scopeIndex" class="detail-scope-row">
              <div class="detail-scope-info">
                <span class="scope-type">{{ rootTypeLabel[scope.rootType] || "存档目录" }}</span>
                <p class="detail-scope-path" :title="cleanDisplayPath(scope.rootPath)">{{ formatScopeDisplay(scope) }}</p>
                <small v-if="scope.rootType === 'managed_game' && formatScopeDisplay(scope) !== cleanDisplayPath(scope.rootPath)" class="scope-subtitle" :title="cleanDisplayPath(scope.rootPath)">实际物理路径：{{ cleanDisplayPath(scope.rootPath) }}</small>
              </div>
              <button class="secondary-button compact-button" type="button" title="在文件资源管理器中打开这个存档目录" @click="openFolder(scope.rootPath)">
                <FolderOpen :size="14" />打开
              </button>
              <button class="secondary-button compact-button" type="button" :disabled="exclusiveBusy || !!runtime" @click="changeSaveDirectory(scope, scopeIndex)">
                <Pencil :size="14" />更改
              </button>
            </div>
          </div>
          <div v-else-if="loading && !precheck" class="detail-scope-empty">
            <p class="empty-hint">正在读取受保护的存档目录...</p>
          </div>
          <div v-else class="detail-scope-empty">
            <p class="empty-hint">未启用存档保护，暂无受保护目录。</p>
          </div>

          <div v-if="saveProtectionEnabled" class="detail-retention-bar">
            <div class="detail-retention-copy">
              <strong>本地版本保留上限</strong>
              <p>超过上限的旧本地版本可在退出游戏后自动清理，也可在此手动清理（当前 {{ versions.length }} 个版本）。</p>
            </div>
            <div class="version-tools">
              <label>保留
                <select :value="keepVersions" :disabled="exclusiveBusy || !!runtime" aria-label="保留保存版本数量" @change="changeKeepVersions(Number(($event.target as HTMLSelectElement).value))">
                  <option :value="1">1 个</option><option :value="3">3 个</option><option :value="5">5 个</option><option :value="10">10 个</option><option :value="20">20 个</option>
                </select>
              </label>
              <button class="secondary-button compact-button" type="button" :disabled="exclusiveBusy || !!runtime || versions.length <= keepVersions" title="清理旧保存版本" @click="pruneVersions"><Trash2 :size="15" />立即清理</button>
            </div>
          </div>
        </section>

        <section v-else class="detail-body-tab-grid" role="tabpanel">
          <div class="detail-section detail-tab-panel">
            <div v-if="cloudSaveStatus?.localUncommittedChanges && !runtime" class="dirty-save-banner" role="status">
              <div class="dirty-save-banner-copy">
                <AlertTriangle :size="15" />
                <span>本地存档目录存在尚未备份的新改动（启动游戏前也会自动保护）。</span>
              </div>
              <button
                class="secondary-button compact-button"
                type="button"
                :disabled="backupBusy || exclusiveBusy || !!runtime"
                @click="backupCurrentSave"
              >
                <LoaderCircle v-if="backupBusy" :size="14" class="spin" />
                <ShieldCheck v-else :size="14" />
                <span>{{ backupBusy ? "备份中..." : "立即备份" }}</span>
              </button>
            </div>

            <div class="detail-panel-subhead">
              <div>
                <h2>游戏本体与本地包</h2>
                <p>管理本地受管文件夹与可上传到游戏商店的 ZIP 本体包。</p>
              </div>
              <button v-if="precheck?.bodyDirectoryExists" class="secondary-button compact-button" type="button" :disabled="!canPackageBody" @click="packageBody">
                <LoaderCircle v-if="bodyPackageTransfer.active.value" :size="14" class="spin" />
                <Archive v-else :size="14" />创建本体 ZIP 包
              </button>
            </div>

            <div v-if="precheck?.bodyDirectoryExists" class="detail-managed-box">
              <span class="detail-managed-label">受管目录</span>
              <code class="detail-managed-path" :title="game.managedPath">{{ game.managedPath }}</code>
              <button class="secondary-button compact-button" type="button" @click="openFolder(game.managedPath)">
                <FolderOpen :size="14" />打开
              </button>
            </div>
            <p v-else class="field-note">{{ precheck ? "游戏本体未安装。可到游戏商店下载，或手动添加本地目录。" : "正在检测游戏本体目录..." }}</p>

            <dl class="detail-facts detail-facts-inline">
              <div><dt>启动文件</dt><dd>{{ game.launch.executableRelativePath }}</dd></div>
              <div><dt>云端标识</dt><dd>{{ game.gameKey }}</dd></div>
              <div>
                <dt>百度网盘</dt>
                <dd class="detail-fact-baidu">
                  <span class="status-dot" :class="{ active: baiduReady() }"></span>
                  <span>{{ baiduLabel() }}</span>
                  <button v-if="!cloudConnectionLoading && !baiduReady()" class="detail-subtle-link" type="button" @click="emit('settings')">{{ baiduActionLabel() }}</button>
                </dd>
              </div>
            </dl>

            <div v-if="bodyVersions.length" class="body-version-list">
              <p class="timeline-caption">本地本体包（{{ bodyVersions.length }}）</p>
              <article v-for="version in bodyVersions" :key="version.versionId" class="body-version-row">
                <div class="body-version-info">
                  <div class="body-version-title"><strong>{{ version.packagePath ? "ZIP 本体包" : "旧本体目录" }}</strong><span>{{ formatDate(version.createdAt) }}</span></div>
                  <small v-if="version.packagePath">本地缓存 · {{ version.excludedItems.length }} 项排除 · {{ bodyUploadLabel(version) }}</small>
                </div>
                <div class="body-version-size"><strong>{{ version.fileCount }} 个文件</strong><span>原始 {{ formatBytes(version.totalBytes) }}<template v-if="version.packageSize"> · ZIP {{ formatBytes(version.packageSize) }}</template></span></div>
                <div v-if="version.packagePath" class="version-actions body-version-actions">
                  <button class="secondary-button compact-button" type="button" :disabled="exclusiveBusy || !!runtime || !baiduReady()" title="上传本体包到百度网盘" @click="uploadBody(version)"><Upload :size="14" />上传</button>
                  <button class="icon-button danger-button" type="button" :disabled="exclusiveBusy || !!runtime" title="删除本地本体包" aria-label="删除本地本体包" @click="deleteBodyPackage(version)"><Trash2 :size="14" /></button>
                </div>
              </article>
            </div>
            <p v-else class="empty-hint detail-no-zip-hint">当前没有本地 ZIP 缓存包。需要上传到云端商店时点击右上角「创建本体 ZIP 包」即可。</p>
          </div>

          <div class="detail-section detail-tab-panel detail-env-strip-card">
            <div v-if="cloudSaveStatus?.localUncommittedChanges && !runtime" class="dirty-save-banner" role="status">
              <div class="dirty-save-banner-copy">
                <AlertTriangle :size="15" />
                <span>本地存档目录存在尚未备份的新改动（启动游戏前也会自动保护）。</span>
              </div>
              <button
                class="secondary-button compact-button"
                type="button"
                :disabled="backupBusy || exclusiveBusy || !!runtime"
                @click="backupCurrentSave"
              >
                <LoaderCircle v-if="backupBusy" :size="14" class="spin" />
                <ShieldCheck v-else :size="14" />
                <span>{{ backupBusy ? "备份中..." : "立即备份" }}</span>
              </button>
            </div>

            <div class="detail-panel-subhead">
              <div>
                <h2>启动前环境检查</h2>
                <p>{{ precheck?.canLaunch ? "本体目录、启动程序与环境检查正常。" : "请根据下方检查结果处理缺失项。" }}</p>
              </div>
              <CheckCircle2 v-if="precheck?.canLaunch" class="detail-ok" :size="20" />
              <AlertTriangle v-else-if="precheck" class="detail-warning" :size="20" />
              <Clock3 v-else class="detail-muted" :size="20" />
            </div>
            <div class="detail-env-checks">
              <div class="check-row">
                <span><Folder :size="15" />游戏本体目录</span>
                <strong v-if="precheck" :class="{ good: precheck.bodyDirectoryExists }">{{ precheck.bodyDirectoryExists ? "已找到" : "缺失" }}</strong>
                <strong v-else>检测中...</strong>
              </div>
              <div class="check-row">
                <span><Play :size="15" />启动程序</span>
                <strong v-if="precheck" :class="{ good: precheck.executableExists }">{{ precheck.executableExists ? "已找到" : "缺失" }}</strong>
                <strong v-else>检测中...</strong>
              </div>
              <div class="check-row">
                <span><ShieldCheck :size="15" />存档保护</span>
                <strong v-if="precheck" :class="{ good: precheck.saveProfileReady && precheck.validScopeCount > 0 }">{{ precheck.saveProfileReady ? `${precheck.validScopeCount} 个范围` : "未启用" }}</strong>
                <strong v-else>检测中...</strong>
              </div>
            </div>
            <div v-if="precheck?.issues.length" class="issue-list"><p v-for="issue in precheck.issues" :key="issue">{{ issue }}</p></div>
          </div>
        </section>
      </div>
    </template>
  </section>

  <Teleport to="body">
    <div v-if="cloudSaveDrawerOpen" class="cover-editor-overlay" @click.self="cloudSaveDrawerOpen = false">
      <section class="cloud-save-dialog" role="dialog" aria-modal="true" aria-label="百度网盘云端存档">
        <header class="cloud-save-header">
          <div><p class="eyebrow">云端存档管理</p><h2>百度网盘云端存档</h2></div>
          <button class="icon-button" type="button" title="关闭" aria-label="关闭" @click="cloudSaveDrawerOpen = false"><X :size="18" /></button>
        </header>
        <div class="cloud-save-body">
          <div v-if="cloudSaveLoading" class="state-panel"><span class="loader"></span><strong>正在加载云端存档列表...</strong></div>
          <div v-else-if="cloudSaveError" class="state-panel error-state"><AlertTriangle :size="22" /><strong>云端存档读取失败</strong><p>{{ cloudSaveError }}</p><button type="button" @click="loadCloudSaveOverview(true)">重试</button></div>
          <div v-else-if="!cloudSaveVersions.length" class="cloud-save-empty">
            <Cloud :size="32" />
            <p>百度网盘上暂无此游戏的云端存档</p>
          </div>
          <article v-for="cVer in cloudSaveVersions" :key="cVer.versionId" class="cloud-save-row">
            <div class="cloud-save-meta">
              <strong>{{ formatDate(cVer.createdAt) }}</strong>
              <span>{{ cVer.fileCount }} 个文件 · {{ formatBytes(cVer.packageSize) }}<template v-if="cVer.deviceName"> · 来自 {{ cVer.deviceName }}</template></span>
            </div>
            <div class="cloud-save-btns">
              <button class="secondary-button compact-button" type="button" :disabled="exclusiveBusy || !!runtime" title="从百度网盘拉取并还原该版本" @click="restoreCloudSave(cVer)"><CloudDownload :size="14" />还原至本机</button>
              <button class="icon-button danger-button" type="button" :disabled="exclusiveBusy || !!runtime" title="从网盘删除" :aria-label="`删除 ${formatDate(cVer.createdAt)} 云端存档`" @click="deleteCloudSave(cVer)"><Trash2 :size="14" /></button>
            </div>
          </article>
        </div>
      </section>
    </div>

    <div v-if="coverEditorOpen && coverImage" class="cover-editor-overlay" @click.self="closeCoverEditor">
      <section class="cover-editor-dialog" role="dialog" aria-modal="true" aria-label="调整游戏封面">
        <header class="cover-editor-header">
          <div><p class="eyebrow">游戏封面</p><h2>调整封面显示</h2><p>拖动图片调整焦点，封面会固定显示为 16:9。</p></div>
          <button class="icon-button" type="button" title="关闭封面编辑" aria-label="关闭封面编辑" :disabled="coverSaving" @click="closeCoverEditor"><X :size="18" /></button>
        </header>
        <div class="cover-editor-content">
          <div class="cover-editor-stage" :class="{ dragging: coverDragging }" @pointerdown="beginCoverDrag" @pointermove="moveCoverDrag" @pointerup="endCoverDrag" @pointercancel="endCoverDrag" @pointerleave="endCoverDrag">
            <img :src="coverSourceUrl" alt="封面裁剪预览" :style="{ width: `${coverGeometry().width}px`, height: `${coverGeometry().height}px`, transform: `translate(${coverOffsetX}px, ${coverOffsetY}px)` }" />
            <span class="cover-editor-ratio">16:9</span>
          </div>
          <div class="cover-editor-controls">
            <label><span>缩放</span><strong>{{ Math.round(coverZoom * 100) }}%</strong><input v-model.number="coverZoom" :disabled="coverSaving" type="range" min="1" max="3" step="0.01" aria-label="封面缩放" /></label>
            <p>建议将游戏标题或主要角色放在裁剪框中央。保存后会同时保留原始图片。</p>
            <button class="secondary-button compact-button" type="button" :disabled="coverSaving" @click="resetCoverPosition">重置位置</button>
          </div>
          <p v-if="coverError" class="error-message" role="alert">{{ coverError }}</p>
        </div>
        <footer class="cover-editor-footer">
          <button class="secondary-button" type="button" :disabled="coverSaving" @click="closeCoverEditor">取消</button>
          <button class="primary-button" type="button" :disabled="coverSaving" @click="saveCover"><LoaderCircle v-if="coverSaving" :size="16" class="spin" /><Upload v-else :size="16" />{{ coverSaving ? "正在保存" : "保存封面" }}</button>
        </footer>
      </section>
    </div>
  </Teleport>
</template>
