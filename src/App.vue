<script setup lang="ts">
import { computed, nextTick, onMounted, onUnmounted, ref, watch } from "vue";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { AlertTriangle, CheckCircle2, CloudDownload, CloudUpload, FolderOpen, Gamepad2, HardDrive, Info, LayoutGrid, Library, Pencil, Play, Plus, RefreshCw, Settings, Search, ShieldCheck, X } from "@lucide/vue";
import { clearCloudGameCoverCache, confirmAction, confirmAppExit, deleteRemoteBodyPackage, discardGameCoverCapture, getBaiduConfig, getBaiduStatus, getCachedCloudGames, getCloudSaveOverview, getElevationStatus, getGameCoverUrl, getGameRuntime, getTask, installCloudGame, launchGame, listCloudGames, listGames, openPathInExplorer, renameGame, restartAsAdmin } from "./api";
import type { AppTask, ElevationStatus } from "./api";
import type { CloudGamePage, CloudGameSummary, CloudGameVersion } from "./api";
import { gameStatusLabel, needsStoreUpload, type Game } from "./domain/game";
import { subscribeTaskChanged, taskPolicyOf, useTaskFeed } from "./taskFeed";
import { getCachedCloudSaveOverview, getCloudCacheEpoch, getStorageCacheEpoch, invalidateCloudCaches, invalidateLocalStorageCaches, rememberCloudSaveOverview } from "./cacheControl";
import { useToasts } from "./toast";
import AddGameWizard from "./components/AddGameWizard.vue";
import GameDetailPage from "./components/GameDetailPage.vue";
import GameStorePage from "./components/GameStorePage.vue";
import LibraryStoragePage from "./components/LibraryStoragePage.vue";
import TransferCenter from "./components/TransferCenter.vue";
import PlatformSettings from "./components/PlatformSettings.vue";

type LibraryView = "all" | "attention";
type LibrarySort = "activity" | "last_played" | "newest_added" | "name_asc" | "oldest_added";
type AppPage = "library" | "store" | "add" | "detail" | "transfers" | "settings" | "storage";

const validSorts: LibrarySort[] = ["activity", "last_played", "newest_added", "name_asc", "oldest_added"];
const savedSort = localStorage.getItem("gamesaver_library_sort") as LibrarySort;

const games = ref<Game[]>([]);
const cloudGames = ref<CloudGameSummary[]>([]);
const pendingStoreUploadKeys = computed(() =>
  new Set(games.value.filter(needsStoreUpload).map((game) => game.gameKey)),
);
const coverUrls = ref<Record<string, string>>({});
const activePage = ref<AppPage>("library");
const storageBackPage = ref<"library" | "settings">("library");
const detailBackPage = ref<"library" | "storage" | "transfers">("library");
const pendingSetupUid = ref<string>();
const activeView = ref<LibraryView>("all");
const activeSort = ref<LibrarySort>(validSorts.includes(savedSort) ? savedSort : "activity");
const librarySearch = ref("");
const storeSearch = ref("");
const loading = ref(true);
const error = ref("");
/** 列表是否已有一次成功结果；只有它为真时刷新才保留旧列表而不是显示全屏加载。 */
const gamesLoaded = ref(false);
/** 上一次成功拉取的时间戳，用于 TTL 判断。 */
let gamesLoadedAt = 0;
const selectedGame = ref<Game | null>(null);
const selectedGameError = ref("");
const selectedGameOpenCloudDrawer = ref(false);
const selectedGameCloudDrawerRequestKey = ref(0);
const pendingCoverCapture = ref<{ captureId: string; gameUid: string } | null>(null);
const cloudInstallUid = ref("");
const cloudOperationTaskId = ref("");
const cloudInstallProgress = ref(0);
const cloudInstallMessage = ref("");
const cloudInstallError = ref("");
const cloudInstallNotice = ref("");
const cloudFeedbackGameKey = ref("");
const storeLoading = ref(false);
const storeLoaded = ref(false);
const storeSyncing = ref(false);
const storeError = ref("");
const storePage = ref(1);
const storeTotalCount = ref(0);
const storeTotalPages = ref(1);
const storeHasMore = ref(false);
const STORE_PAGE_SIZE = 12;
const LIBRARY_PAGE_SIZE = 12;
const storePageCache = new Map<string, { expiresAt: number; page: CloudGamePage }>();
const storePageRequests = new Map<string, { epoch: number; promise: Promise<CloudGamePage> }>();
const STORE_CACHE_TTL_MS = 5 * 60_000;
let storeCacheEpoch = 0;
/**
 * 游戏库列表的缓存有效期。
 *
 * 与商店不同，游戏库此前**完全没有**缓存守卫：任何一次 `loadGames()` 都真发请求，
 * 并在等待期间用全屏「正在加载游戏库」把已经拿到的列表整个盖掉。而列表绝大多数
 * 时候没有变化（16 个游戏 → 一次 IPC + 约 32 次文件系统健康探测）。
 *
 * 这里给一个**短 TTL**而不是永久缓存：后端的游戏状态会在没有任何用户动作时变化
 * ——云存档同步结束、启动会话结束、本体更新、自动清理——永久缓存会把这些变化挡在
 * 外面。TTL 到点后的重新拉取会保留旧列表（见模板），所以用户不会再看到全屏加载。
 *
 * 会真正改动列表的动作（添加/安装/卸载/删除/改名/封面/存档目录）一律走 `force`，
 * 不受 TTL 影响。
 */
const GAMES_CACHE_TTL_MS = 30_000;
const libraryPage = ref(1);
const elevationStatus = ref<ElevationStatus | null>(null);
const elevationLoading = ref(false);
const elevationError = ref("");
/**
 * 任务列表由全应用共享的任务流提供：后端推送 `task-changed`，定时轮询只作兜底。
 * 这里把它派生成三个信号——角标计数、「该游戏是否在运行」、「云存档未同步」。
 *
 * 分流依据一律取自后端的 `category`（策略表在 `taskFeed.ts`）。前端不再维护任务
 * 类型白名单：那份白名单此前写了两份、且只覆盖 20 个任务类型里的 6 个。
 */
const taskFeed = useTaskFeed();
const tasks = taskFeed.tasks;
const toastState = useToasts();
const toasts = toastState.toasts;
const railContextMenu = ref<{ game: Game; x: number; y: number } | null>(null);
const railRenameGame = ref<Game | null>(null);
const railRenameValue = ref("");
const railRenameSaving = ref(false);
const railRenameError = ref("");
const railRenameInputRef = ref<HTMLInputElement | null>(null);
const observedTaskStatuses = new Map<string, AppTask["status"]>();
const observedRemovalCommits = new Set<string>();
let taskBaselineCaptured = taskFeed.loading ? !taskFeed.loading.value : true;
if (tasks.value.length > 0) {
  for (const task of tasks.value) {
    observedTaskStatuses.set(task.taskId, task.status);
  }
  taskBaselineCaptured = true;
}
if (taskFeed.loading) {
  watch(taskFeed.loading, (isLoading) => {
    if (!isLoading) taskBaselineCaptured = true;
  });
}

const isActiveTask = (task: AppTask) => task.status === "pending" || task.status === "running";

const activeTransferTasks = computed(
  () => tasks.value.filter((task) => isActiveTask(task) && taskPolicyOf(task).badge),
);
const activeTransferCount = computed(() => activeTransferTasks.value.length);
const primaryTransferTask = computed(() => activeTransferTasks.value[0] ?? null);
const recentCompletedTransfer = ref<{ taskId: string; gameUid?: string; label: string } | null>(null);
let recentCompletedTransferTimer: ReturnType<typeof setTimeout> | undefined;

function clearRecentCompletedTransfer() {
  if (recentCompletedTransferTimer) clearTimeout(recentCompletedTransferTimer);
  recentCompletedTransferTimer = undefined;
  recentCompletedTransfer.value = null;
}

function showRecentCompletedTransfer(task: AppTask) {
  clearRecentCompletedTransfer();
  const matchedGame = task.gameUid
    ? (games.value.find((g) => g.gameUid === task.gameUid)?.displayName
      || cloudGames.value.find((g) => g.gameUid === task.gameUid)?.displayName)
    : "";
  const action = task.message || taskPolicyOf(task).label;
  recentCompletedTransfer.value = {
    taskId: task.taskId,
    gameUid: task.gameUid,
    label: matchedGame ? `已完成：${matchedGame} · ${action}` : `已完成：${action}`,
  };
  recentCompletedTransferTimer = setTimeout(clearRecentCompletedTransfer, 10_000);
}
const primaryTransferLabel = computed(() => {
  const task = primaryTransferTask.value;
  if (!task) return "";
  const matchedGame = task.gameUid
    ? (games.value.find((g) => g.gameUid === task.gameUid)?.displayName
      || cloudGames.value.find((g) => g.gameUid === task.gameUid)?.displayName)
    : "";
  const extra = activeTransferCount.value > 1 ? ` 等 ${activeTransferCount.value} 项` : "";
  const action = task.message || taskPolicyOf(task).label;
  return matchedGame ? `${matchedGame} · ${action}${extra}` : `${action}${extra}`;
});

// launch_game 的生命周期 == 整场游戏会话，所以它就是「该游戏是否在运行」在这个
// 列表里现成的信号，与详情页的 runtime 同源（后端都会在会话结束时清掉）。
const runningGameUids = computed(
  () =>
    new Set(
      tasks.value
        .filter((task) => task.category === "session" && isActiveTask(task) && task.gameUid)
        .map((task) => task.gameUid as string),
    ),
);
const runningGameCount = computed(() => runningGameUids.value.size);
const syncingGameUids = computed(
  () =>
    new Set(
      tasks.value
        .filter(
          (task) =>
            (task.taskType === "sync_cloud_save" || task.taskType === "restore_cloud_save")
            && isActiveTask(task)
            && task.gameUid,
        )
        .map((task) => task.gameUid as string),
    ),
);

// 自动同步是后台静默触发的，唯一的「响」就落在失败信号 + 传输中心的重试入口上。
// 只统计上传同步（sync_cloud_save），不把云端还原失败误标成「未同步到网盘」；
// 同一游戏可能堆着多条历史同步记录，只有「最近一条」才代表当前状态——否则一次
// 早先的失败会永远钉在卡片上，哪怕后来已经同步成功。
const unsyncedSyncTasks = computed(() => {
  const latestSyncByGame = new Map<string, AppTask>();
  for (const task of tasks.value) {
    if (task.taskType !== "sync_cloud_save" || !task.gameUid) continue;
    const current = latestSyncByGame.get(task.gameUid);
    if (!current || parseTimestamp(task.createdAt) > parseTimestamp(current.createdAt)) {
      latestSyncByGame.set(task.gameUid, task);
    }
  }
  return [...latestSyncByGame.values()].filter(
    (task) => task.status === "failed" || task.status === "interrupted",
  );
});
const unsyncedGameUids = computed(
  () => new Set(unsyncedSyncTasks.value.map((task) => task.gameUid as string)),
);
const syncAttentionCount = computed(() => unsyncedSyncTasks.value.length);
let cloudInstallTimer: ReturnType<typeof setTimeout> | undefined;
let cloudEventWakeTimer: ReturnType<typeof setTimeout> | undefined;
let cloudOperationWake: (() => void) | undefined;
let stopCloudTaskSubscription: (() => void) | undefined;
let cloudFeedbackTimer: ReturnType<typeof setTimeout> | undefined;
let stopCoverCaptureRoute: UnlistenFn | undefined;
let stopExitGuard: UnlistenFn | undefined;
let stopStoreInvalidation: UnlistenFn | undefined;
let stopLibraryChanged: UnlistenFn | undefined;
let appDisposed = false;
let exitPromptOpen = false;
let gamesLoadGeneration = 0;
let storeLoadGeneration = 0;
let cloudOperationGeneration = 0;
let quickLaunchGeneration = 0;
const quickLaunchPending = ref<Set<string>>(new Set());
let libraryRefreshTimer: ReturnType<typeof setTimeout> | undefined;
let libraryRefreshCheckTimer: ReturnType<typeof setTimeout> | undefined;

function parseTimestamp(raw?: string): number {
  if (!raw) return 0;
  const num = Number(raw);
  if (Number.isFinite(num) && num > 0) {
    return num > 1e11 ? num : num * 1000;
  }
  const parsed = Date.parse(raw);
  return Number.isFinite(parsed) ? parsed : 0;
}

const filteredGames = computed(() => {
  const keyword = librarySearch.value.trim().toLocaleLowerCase();
  const result = games.value.filter((game) => {
    if (keyword && !game.displayName.toLocaleLowerCase().includes(keyword)) return false;
    const needsAttention = gameStatusLabel(game) !== "可启动";
    if (activeView.value === "attention") return needsAttention;
    return !needsAttention;
  });

  const orderMap = new Map<string, number>();
  games.value.forEach((g, idx) => orderMap.set(g.gameUid, idx));

  const getAddedTime = (g: Game): number => {
    if (g.addedAt) {
      const t = parseTimestamp(g.addedAt);
      if (t > 0) return t;
    }
    const idx = orderMap.get(g.gameUid) ?? 0;
    return 1700000000000 + idx * 1000;
  };

  const getPlayedTime = (g: Game): number => {
    return parseTimestamp(g.lastPlayedAt);
  };

  const getActivityTime = (g: Game): number => {
    return Math.max(getPlayedTime(g), getAddedTime(g));
  };

  return [...result].sort((a, b) => {
    switch (activeSort.value) {
      case "activity": {
        const diff = getActivityTime(b) - getActivityTime(a);
        if (diff !== 0) return diff;
        return (orderMap.get(b.gameUid) ?? 0) - (orderMap.get(a.gameUid) ?? 0);
      }
      case "last_played": {
        const playedA = getPlayedTime(a);
        const playedB = getPlayedTime(b);
        if (playedA !== playedB) return playedB - playedA;
        const addedDiff = getAddedTime(b) - getAddedTime(a);
        if (addedDiff !== 0) return addedDiff;
        return (orderMap.get(b.gameUid) ?? 0) - (orderMap.get(a.gameUid) ?? 0);
      }
      case "newest_added": {
        const addedDiff = getAddedTime(b) - getAddedTime(a);
        if (addedDiff !== 0) return addedDiff;
        return (orderMap.get(b.gameUid) ?? 0) - (orderMap.get(a.gameUid) ?? 0);
      }
      case "oldest_added": {
        const addedDiff = getAddedTime(a) - getAddedTime(b);
        if (addedDiff !== 0) return addedDiff;
        return (orderMap.get(a.gameUid) ?? 0) - (orderMap.get(b.gameUid) ?? 0);
      }
      case "name_asc": {
        const cmp = a.displayName.localeCompare(b.displayName, "zh-CN", { numeric: true });
        if (cmp !== 0) return cmp;
        return (orderMap.get(a.gameUid) ?? 0) - (orderMap.get(b.gameUid) ?? 0);
      }
      default:
        return 0;
    }
  });
});

const libraryPageCount = computed(() => Math.max(1, Math.ceil(filteredGames.value.length / LIBRARY_PAGE_SIZE)));
watch(libraryPageCount, (count) => {
  libraryPage.value = Math.min(Math.max(1, libraryPage.value), count);
}, { flush: "sync" });
const pagedGames = computed(() => {
  const page = Math.min(libraryPage.value, libraryPageCount.value);
  const start = (page - 1) * LIBRARY_PAGE_SIZE;
  return filteredGames.value.slice(start, start + LIBRARY_PAGE_SIZE);
});

const libraryPageItems = computed(() => {
  const current = libraryPage.value;
  const total = libraryPageCount.value;
  if (total <= 7) {
    return Array.from({ length: total }, (_, i) => i + 1);
  }
  const items: (number | string)[] = [];
  items.push(1);
  if (current > 3) {
    items.push("...");
  }
  const start = Math.max(2, current - 1);
  const end = Math.min(total - 1, current + 1);
  for (let i = start; i <= end; i++) {
    items.push(i);
  }
  if (current < total - 2) {
    items.push("...");
  }
  items.push(total);
  return items;
});

const pageTitle = computed(() => activeView.value === "all" ? "全部游戏" : "需要处理");
const readyGameCount = computed(() => games.value.filter((game) => gameStatusLabel(game) === "可启动").length);
const attentionGameCount = computed(() => games.value.length - readyGameCount.value);
const isLibrarySplit = computed(
  () => activePage.value === "library" || (activePage.value === "detail" && Boolean(selectedGame.value)),
);
const libraryEmptyTitle = computed(() => {
  if (!games.value.length) return "还没有加入游戏";
  if (librarySearch.value.trim()) return "没有匹配的游戏";
  if (activeView.value === "attention") return "没有需要处理的游戏";
  return readyGameCount.value ? "没有匹配的游戏" : "当前没有可启动的游戏";
});
const libraryEmptyDescription = computed(() => {
  if (!games.value.length) return "添加游戏本体后，它会出现在这里。";
  if (librarySearch.value.trim()) return "调整搜索关键词，或切换到另一个视图。";
  if (activeView.value === "attention") return "所有游戏当前都可以启动。";
  return readyGameCount.value
    ? "调整搜索关键词，或切换到另一个视图。"
    : "待处理的游戏会显示在「需要处理」中。完成设置后即可在这里启动。";
});

let storeSearchTimer: ReturnType<typeof setTimeout> | undefined;

watch([librarySearch, activeView, activeSort], () => {
  if (activeSort.value) {
    localStorage.setItem("gamesaver_library_sort", activeSort.value);
  }
  libraryPage.value = 1;
});

watch(storeSearch, () => {
  if (storeSearchTimer) clearTimeout(storeSearchTimer);
  storeSearchTimer = undefined;
  storePage.value = 1;
  storeLoadGeneration++;
  if (activePage.value !== "store" || appDisposed) return;
  storeSearchTimer = setTimeout(() => {
    storeSearchTimer = undefined;
    if (activePage.value === "store" && !appDisposed) void loadStore(false, 1);
  }, 280);
});

function loadGameCovers(list: Game[]) {
  const nextUrls: Record<string, string> = {};
  for (const game of list) {
    if (game.cover) {
      const tag = game.cover.displayPath || game.lastPlayedAt || "1";
      nextUrls[game.gameUid] = getGameCoverUrl(game.gameUid, tag);
    }
  }
  coverUrls.value = nextUrls;
}

/**
 * 正在拉列表且已有旧数据 —— 来自工具栏「刷新」或详情页动作。此时保留旧列表、只在
 * 工具栏出行内提示；`loading` 为真但**没有**旧数据时才是首次加载，仍走全屏面板。
 */
const refreshing = computed(() => loading.value && gamesLoaded.value);
/** 有旧数据可显示时的刷新失败：改为列表上方的提示条，不整页替换掉列表。 */
const refreshingError = computed(() => Boolean(error.value) && gamesLoaded.value);

/**
 * 把最新列表同步给「当前选中的游戏」，并在它已被删除时退出详情页。
 * 缓存命中也要走这一步 —— 否则详情页会拿着一个旧对象。
 */
function syncSelectedGame(loaded: Game[]) {
  if (!selectedGame.value) return;
  const refreshedGame = loaded.find((game) => game.gameUid === selectedGame.value?.gameUid);
  selectedGame.value = refreshedGame || null;
  if (!refreshedGame && activePage.value === "detail") {
    activePage.value = "library";
  }
}

/**
 * 拉取游戏库。
 *
 * `force` 为真时忽略缓存 —— 所有会改动列表的用户动作都必须走这条；TTL 只用来挡住
 * 纯粹的重复拉取（切页面、事件抖动）。
 */
async function loadGames(force = false) {
  // 缓存命中：不发请求，也不碰 `loading`。`loading` 只在**从没有过数据**时才置真，
  // 所以刷新期间旧列表继续显示，由工具栏的行内提示表达「正在刷新」。
  if (!force && gamesLoaded.value && Date.now() - gamesLoadedAt < GAMES_CACHE_TTL_MS) {
    syncSelectedGame(games.value);
    return;
  }
  const generation = ++gamesLoadGeneration;
  loading.value = !gamesLoaded.value;
  error.value = "";
  try {
    const loaded = await listGames();
    if (generation !== gamesLoadGeneration) return;
    games.value = loaded;
    gamesLoaded.value = true;
    gamesLoadedAt = Date.now();
    syncSelectedGame(loaded);
    void loadGameCovers(loaded);
  } catch (reason) {
    if (generation !== gamesLoadGeneration) return;
    error.value = String(reason);
    // 失败也要记时间，否则紧接着的每次导航都会再打一次后端（失败时反而最费）。
    // 已有数据时保留旧列表：一次刷新失败不该让整个库变成错误页。
    gamesLoadedAt = Date.now();
  } finally {
    if (generation === gamesLoadGeneration) {
      loading.value = false;
    }
  }
}

function scheduleLibraryRefresh() {
  if (libraryRefreshTimer) clearTimeout(libraryRefreshTimer);
  libraryRefreshTimer = setTimeout(() => {
    libraryRefreshTimer = undefined;
    void loadGames(true);
  }, 120);
}

function handleLibraryChanged() {
  if (appDisposed) return;
  invalidateLocalStorageCaches();
  gamesLoadedAt = 0;
  scheduleLibraryRefresh();
}

function scheduleLibraryRefreshCheck() {
  if (libraryRefreshCheckTimer) clearTimeout(libraryRefreshCheckTimer);
  if (activePage.value !== "library" || appDisposed) {
    libraryRefreshCheckTimer = undefined;
    return;
  }
  libraryRefreshCheckTimer = setTimeout(() => {
    libraryRefreshCheckTimer = undefined;
    if (activePage.value !== "library" || appDisposed) return;
    void loadGames().finally(scheduleLibraryRefreshCheck);
  }, GAMES_CACHE_TTL_MS);
}

watch(activePage, (page, previousPage) => {
  quickLaunchGeneration++;
  if (previousPage === "store" && page !== "store") {
    clearCloudInstallFeedback();
    if (storeSearchTimer) clearTimeout(storeSearchTimer);
    storeSearchTimer = undefined;
    storeLoadGeneration++;
    storeLoading.value = false;
  }
  if (page === "library" && previousPage !== "library") {
    void loadGames().finally(scheduleLibraryRefreshCheck);
  } else if (page !== "library") {
    scheduleLibraryRefreshCheck();
  }
}, { flush: "sync" });

watch(tasks, (nextTasks) => {
  if (!taskBaselineCaptured) {
    for (const task of nextTasks) {
      observedTaskStatuses.set(task.taskId, task.status);
    }
    taskBaselineCaptured = true;
    return;
  }
  let sessionFinished = false;
  let installationFinished = false;
  let accountRestored = false;
  let libraryMigrated = false;
  let localRemovalChanged = false;
  let cloudStoreChanged = false;
  let cloudPublicationFinished = false;
  let localStorageChanged = false;
  let cloudContentChanged = false;
  let newlyCompletedTransfer: AppTask | null = null;
  for (const task of nextTasks) {
    const previousStatus = observedTaskStatuses.get(task.taskId);
    const transitionedToDone = !isActiveTask(task) && previousStatus !== task.status;
    if (
      taskPolicyOf(task).badge
      && task.category !== "session"
      && task.status === "success"
      && (!previousStatus || isActiveTask({ ...task, status: previousStatus }))
    ) {
      newlyCompletedTransfer = task;
    }
    if (["upload_game_body_package", "delete_remote_body_package", "repair_cloud_body_manifest"].includes(task.taskType)
        && transitionedToDone) {
      cloudStoreChanged = true;
      cloudContentChanged = true;
    }
    if (["sync_cloud_save", "cloud_account_sync", "restore_cloud_account"].includes(task.taskType)
        && transitionedToDone) {
      cloudContentChanged = true;
    }
    if (["add_game", "package_game_body", "delete_game_body_package", "restore_save_version", "restore_cloud_save", "delete_save_version", "prune_save_versions"].includes(task.taskType)
        && transitionedToDone) {
      localStorageChanged = true;
    }
    if (["upload_game_body_package", "repair_cloud_body_manifest"].includes(task.taskType)
        && task.status === "success" && previousStatus !== "success") {
      cloudPublicationFinished = true;
    }
    if (["uninstall_game_body", "remove_game_from_library", "retry_game_removal", "update_game_body", "retry_game_body_update"].includes(task.taskType)) {
      if ((task.progress >= 30 && !observedRemovalCommits.has(task.taskId))
          || transitionedToDone) {
        observedRemovalCommits.add(task.taskId);
        localRemovalChanged = true;
      }
    }
    if (task.category === "session" && (!previousStatus || isActiveTask({ ...task, status: previousStatus })) && !isActiveTask(task)) {
      sessionFinished = true;
    }
    if (task.taskType === "install_cloud_game" && task.status === "success" && previousStatus !== "success") {
      installationFinished = true;
    }
    if (task.taskType === "restore_cloud_account" && task.status === "success" && previousStatus !== "success") {
      accountRestored = true;
    }
    if (["set_library_root", "resume_library_migration"].includes(task.taskType) && task.status === "success" && previousStatus !== "success") {
      libraryMigrated = true;
    }
    observedTaskStatuses.set(task.taskId, task.status);
  }
  if (activeTransferCount.value > 0) {
    clearRecentCompletedTransfer();
  } else if (newlyCompletedTransfer) {
    showRecentCompletedTransfer(newlyCompletedTransfer);
  }
  if (sessionFinished || installationFinished || accountRestored || libraryMigrated || localRemovalChanged || localStorageChanged) {
    invalidateLocalStorageCaches();
  }
  if (cloudContentChanged) {
    invalidateCloudCaches();
  }
  if (sessionFinished || installationFinished || accountRestored || libraryMigrated || localRemovalChanged || cloudPublicationFinished) {
    if (accountRestored || libraryMigrated || localRemovalChanged || cloudPublicationFinished) gamesLoadedAt = 0;
    scheduleLibraryRefresh();
  }
  if (installationFinished || cloudStoreChanged || accountRestored || localRemovalChanged) {
    invalidateStoreCache();
    if (activePage.value === "store" && !cloudInstallUid.value) void loadStore(false, storePage.value);
  }
});

function scrollToContentTop() {
  const container = document.querySelector(".content-area");
  if (container) {
    container.scrollTo({ top: 0, behavior: "smooth" });
  }
}

function invalidateStoreCache() {
  storePageCache.clear();
  storePageRequests.clear();
  storeCacheEpoch++;
  storeLoadGeneration++;
  storeLoading.value = false;
  storeSyncing.value = false;
}

function handleStoreInvalidated(payload: { reset?: boolean } | undefined) {
  if (appDisposed) return;
  invalidateStoreCache();
  if (payload?.reset) {
    invalidateCloudCaches({ accountChanged: true });
    clearCloudGameCoverCache();
    cloudGames.value = [];
    storeLoaded.value = false;
    storeSyncing.value = false;
    storePage.value = 1;
    storeTotalCount.value = 0;
    storeTotalPages.value = 1;
    storeHasMore.value = false;
    storeError.value = "";
    endCloudOperation();
    clearCloudInstallFeedback();
  } else {
    invalidateCloudCaches();
  }
  if (activePage.value === "store") void loadStore(false);
}

function applyStorePage(result: CloudGamePage) {
  cloudGames.value = result.games;
  storePage.value = result.page;
  storeTotalCount.value = result.totalCount;
  storeTotalPages.value = result.totalPages;
  storeHasMore.value = result.hasMore;
}

async function loadStore(force = false, page = storePage.value, keyword = storeSearch.value) {
  if (appDisposed) return;
  const normalizedKeyword = keyword.trim();
  if (force) invalidateStoreCache();
  const key = JSON.stringify([page, normalizedKeyword]);
  const epoch = storeCacheEpoch;
  const generation = ++storeLoadGeneration;
  storeError.value = "";
  const cached = storePageCache.get(key);
  if (cached && Date.now() < cached.expiresAt) {
    applyStorePage(cached.page);
    storeLoaded.value = true;
    storeLoading.value = false;
    storeSyncing.value = false;
    return;
  }
  storeLoading.value = true;
  let liveResolved = false;
  if (!force && !storeLoaded.value) {
    void getCachedCloudGames(page, STORE_PAGE_SIZE, normalizedKeyword)
      .then((snapshot) => {
        if (
          !snapshot
          || liveResolved
          || epoch !== storeCacheEpoch
          || generation !== storeLoadGeneration
          || appDisposed
        ) {
          return;
        }
        applyStorePage(snapshot);
        storeLoaded.value = true;
        storeLoading.value = false;
        storeSyncing.value = true;
      })
      .catch(() => {});
  }
  const pending = storePageRequests.get(key);
  const requestedAt = Date.now();
  const request = pending?.epoch === epoch
    ? pending.promise
    : listCloudGames(page, STORE_PAGE_SIZE, normalizedKeyword, force);
  storePageRequests.set(key, { epoch, promise: request });
  try {
    const result = await request;
    liveResolved = true;
    if (epoch !== storeCacheEpoch || appDisposed) return;
    storePageCache.set(key, {
      expiresAt: requestedAt + Math.min(result.cacheTtlMs ?? STORE_CACHE_TTL_MS, STORE_CACHE_TTL_MS),
      page: result,
    });
    if (storePageCache.size > 12) {
      const oldestKey = storePageCache.keys().next().value;
      if (oldestKey !== undefined) storePageCache.delete(oldestKey);
    }
    if (generation !== storeLoadGeneration) return;
    applyStorePage(result);
    storeLoaded.value = true;
    storeSyncing.value = false;
  } catch (reason) {
    liveResolved = true;
    if (generation !== storeLoadGeneration) return;
    if (!storeLoaded.value && page === 1) {
      cloudGames.value = [];
      storeTotalCount.value = 0;
      storeTotalPages.value = 1;
      storeHasMore.value = false;
    }
    storeError.value = String(reason);
  } finally {
    if (storePageRequests.get(key)?.promise === request) storePageRequests.delete(key);
    if (generation === storeLoadGeneration) {
      storeLoading.value = false;
      storeSyncing.value = false;
    }
  }
}

function refreshStore() {
  void loadStore(true, storePage.value, storeSearch.value);
}

function changeStorePage(page: number) {
  if (page < 1 || page > storeTotalPages.value || page === storePage.value) return;
  void loadStore(false, page, storeSearch.value).then(() => {
    scrollToContentTop();
  });
}

function changeLibraryPage(page: number) {
  if (page < 1 || page > libraryPageCount.value || page === libraryPage.value) return;
  libraryPage.value = page;
  scrollToContentTop();
}

async function loadElevationStatus() {
  try {
    elevationStatus.value = await getElevationStatus();
  } catch (reason) {
    elevationError.value = String(reason);
  }
}

async function restartWithAdmin() {
  elevationLoading.value = true;
  elevationError.value = "";
  try {
    await restartAsAdmin();
  } catch (reason) {
    elevationLoading.value = false;
    elevationError.value = String(reason);
  }
}

async function handleExitBlocked(payload: { runningCount?: number; activeTaskCount?: number } | undefined) {
  if (exitPromptOpen) return;
  exitPromptOpen = true;
  try {
    const count = payload?.runningCount ?? 0;
    const taskCount = payload?.activeTaskCount ?? 0;
    const warnings: string[] = [];
    if (count > 0) {
      warnings.push(`有 ${count} 个游戏正在运行。\n现在关闭 GameSaver，本次游玩的存档将不会被自动提交，也不会生成新的存档版本。`);
    }
    if (taskCount > 0) {
      warnings.push(`有 ${taskCount} 项后台任务尚未完成。\n关闭会中断正在进行的同步、压缩、上传等操作，未完成的任务可能需要重试。`);
    }
    const confirmed = await confirmAction(
      [...warnings, "仍要关闭 GameSaver 吗？"].join("\n\n"),
    );
    if (!confirmed) return;
    await confirmAppExit();
  } catch (reason) {
    console.error("确认退出失败", reason);
  } finally {
    exitPromptOpen = false;
  }
}

onMounted(() => {
  window.addEventListener("keydown", handleGlobalKeydown);
  window.addEventListener("click", closeRailContextMenu);
  window.addEventListener("resize", closeRailContextMenu);
  void listen<{ reset: boolean }>("cloud-store-invalidated", (event) => {
    handleStoreInvalidated(event.payload);
  }).then((unlisten) => {
    if (appDisposed) unlisten();
    else stopStoreInvalidation = unlisten;
  }).catch((reason) => {
    console.error("监听商店缓存变更失败", reason);
  });
  void listen<{ revision?: number }>("library-changed", () => {
    handleLibraryChanged();
  }).then((unlisten) => {
    if (appDisposed) unlisten();
    else stopLibraryChanged = unlisten;
  }).catch((reason) => {
    console.error("监听游戏库变更事件失败", reason);
  });
  stopCloudTaskSubscription = subscribeTaskChanged((payload) => {
    if (appDisposed || !cloudOperationTaskId.value || !cloudOperationWake) return;
    if (payload.taskId && payload.taskId !== cloudOperationTaskId.value) return;
    if (cloudEventWakeTimer) clearTimeout(cloudEventWakeTimer);
    cloudEventWakeTimer = setTimeout(() => {
      cloudEventWakeTimer = undefined;
      cloudOperationWake?.();
    }, 60);
  });
  void loadGames().finally(scheduleLibraryRefreshCheck);
  void loadElevationStatus();
  void listen<{ captureId: string; gameUid: string }>("cover-capture-ready", async (event) => {
    if (activePage.value === "detail" && selectedGame.value?.gameUid === event.payload.gameUid) return;
    let game = games.value.find((item) => item.gameUid === event.payload.gameUid);
    if (!game) {
      await loadGames();
      game = games.value.find((item) => item.gameUid === event.payload.gameUid);
    }
    if (!game) {
      void discardGameCoverCapture(event.payload.captureId);
      return;
    }
    selectedGame.value = game;
    selectedGameError.value = "";
    pendingCoverCapture.value = event.payload;
    detailBackPage.value = activePage.value === "storage" ? "storage" : "library";
    activePage.value = "detail";
  }).then((unlisten) => {
    if (appDisposed) unlisten();
    else stopCoverCaptureRoute = unlisten;
  }).catch((reason) => {
    console.error("监听封面截图跳转事件失败", reason);
  });
  void listen<{ runningCount: number; activeTaskCount: number }>("app-exit-blocked", (event) => {
    void handleExitBlocked(event.payload);
  }).then((unlisten) => {
    if (appDisposed) unlisten();
    else stopExitGuard = unlisten;
  }).catch((reason) => {
    console.error("监听退出拦截事件失败", reason);
  });
});
onUnmounted(() => {
  appDisposed = true;
  window.removeEventListener("keydown", handleGlobalKeydown);
  window.removeEventListener("click", closeRailContextMenu);
  window.removeEventListener("resize", closeRailContextMenu);
  clearCloudInstallFeedback();
  clearRecentCompletedTransfer();
  stopCoverCaptureRoute?.();
  stopExitGuard?.();
  stopStoreInvalidation?.();
  stopLibraryChanged?.();
  stopCloudTaskSubscription?.();
  stopCloudTaskSubscription = undefined;
  taskFeed.release();
  endCloudOperation();
  if (storeSearchTimer) clearTimeout(storeSearchTimer);
  if (libraryRefreshTimer) clearTimeout(libraryRefreshTimer);
  if (libraryRefreshCheckTimer) clearTimeout(libraryRefreshCheckTimer);
  coverUrls.value = {};
});

function openAddGame() {
  closeRailContextMenu();
  activePage.value = "add";
}

function cleanDisplayPath(rawPath: string): string {
  return rawPath.replace(/^\\\\\?\\UNC\\/i, "\\\\").replace(/^\\\\\?\\/i, "");
}

function openRailContextMenu(event: MouseEvent, game: Game) {
  const menuWidth = 208;
  const menuHeight = 236;
  const vw = typeof window !== "undefined" ? window.innerWidth : 1200;
  const vh = typeof window !== "undefined" ? window.innerHeight : 760;
  const x = Math.max(8, Math.min(event.clientX, vw - menuWidth - 8));
  const y = Math.max(8, Math.min(event.clientY, vh - menuHeight - 48));
  railContextMenu.value = { game, x, y };
}

function closeRailContextMenu() {
  railContextMenu.value = null;
}

function handleRailDoubleClick(game: Game) {
  closeRailContextMenu();
  if (gameStatusLabel(game) === "可启动") {
    void quickLaunch(game);
  } else {
    openGame(game);
  }
}

async function openGameManagedFolder(game: Game) {
  closeRailContextMenu();
  const path = cleanDisplayPath(game.managedPath || "").trim();
  if (!path) {
    toastState.showToast("该游戏尚未配置本地受管目录", { kind: "warning" });
    return;
  }
  try {
    await openPathInExplorer(path);
  } catch (reason) {
    toastState.showToast(`打开目录失败：${String(reason)}`, { kind: "error" });
  }
}

function openRailRename(game: Game) {
  closeRailContextMenu();
  railRenameGame.value = game;
  railRenameValue.value = game.displayName;
  railRenameError.value = "";
  void nextTick(() => {
    railRenameInputRef.value?.focus();
    railRenameInputRef.value?.select();
  });
}

function closeRailRename() {
  if (railRenameSaving.value) return;
  railRenameGame.value = null;
  railRenameError.value = "";
}

async function submitRailRename() {
  const target = railRenameGame.value;
  if (!target || railRenameSaving.value) return;
  const nextName = railRenameValue.value.trim();
  if (!nextName) {
    railRenameError.value = "游戏名称不能为空";
    return;
  }
  if (nextName === target.displayName) {
    railRenameGame.value = null;
    return;
  }
  railRenameSaving.value = true;
  railRenameError.value = "";
  try {
    const updated = await renameGame(target.gameUid, nextName);
    target.displayName = updated.displayName;
    if (selectedGame.value?.gameUid === target.gameUid) {
      selectedGame.value = { ...selectedGame.value, displayName: updated.displayName };
    }
    railRenameGame.value = null;
    invalidateLocalStorageCaches();
    toastState.showToast(`已重命名为「${updated.displayName}」`, { kind: "success" });
    void loadGames(true);
  } catch (reason) {
    railRenameError.value = String(reason);
  } finally {
    railRenameSaving.value = false;
  }
}

function focusActiveSearchInput(): boolean {
  const selector = activePage.value === "store"
    ? ".store-topbar .search-box input"
    : activePage.value === "storage"
      ? ".storage-search-input input"
      : activePage.value === "transfers"
        ? ".downloads-search-input input"
        : ".rail-search input";
  const input = document.querySelector<HTMLInputElement>(selector);
  if (!input) return false;
  input.focus();
  input.select();
  return true;
}

function isEditableTarget(target: EventTarget | null): boolean {
  if (!target || typeof target !== "object") return false;
  const el = target as { tagName?: string; isContentEditable?: boolean };
  return Boolean(el.isContentEditable) || el.tagName === "INPUT" || el.tagName === "TEXTAREA" || el.tagName === "SELECT";
}

function hasOpenOverlay(): boolean {
  return Boolean(document.querySelector(".modal-backdrop, .cover-editor-overlay, .manage-menu-popover"));
}

function navigateBackByShortcut() {
  if (activePage.value === "detail") {
    activePage.value = detailBackPage.value;
  } else if (activePage.value === "storage") {
    activePage.value = storageBackPage.value;
  } else if (activePage.value === "store" || activePage.value === "transfers" || activePage.value === "settings") {
    activePage.value = "library";
  }
}

function handleGlobalKeydown(event: KeyboardEvent) {
  if (appDisposed) return;
  const key = event.key;
  const mod = event.ctrlKey || event.metaKey;

  if (mod && !event.altKey && key.toLowerCase() === "f") {
    if (focusActiveSearchInput()) {
      event.preventDefault();
    }
    return;
  }

  if (key === "Escape") {
    if (railContextMenu.value) {
      closeRailContextMenu();
      event.preventDefault();
      return;
    }
    if (railRenameGame.value) {
      closeRailRename();
      event.preventDefault();
      return;
    }
    if (!event.defaultPrevented && !isEditableTarget(event.target) && !hasOpenOverlay()) {
      if (activePage.value === "detail") {
        activePage.value = detailBackPage.value;
        event.preventDefault();
      } else if (activePage.value === "storage") {
        activePage.value = storageBackPage.value;
        event.preventDefault();
      }
    }
    return;
  }

  if (event.altKey && !mod && key === "ArrowLeft") {
    if (!isEditableTarget(event.target) && !hasOpenOverlay() && !railRenameGame.value) {
      navigateBackByShortcut();
      event.preventDefault();
    }
    return;
  }

  if (mod && !event.altKey && !event.shiftKey && !isEditableTarget(event.target) && !hasOpenOverlay() && !railRenameGame.value) {
    if (key === "1") {
      closeRailContextMenu();
      activePage.value = "library";
      event.preventDefault();
    } else if (key === "2") {
      closeRailContextMenu();
      openStore();
      event.preventDefault();
    } else if (key === "3") {
      closeRailContextMenu();
      openStorage("library");
      event.preventDefault();
    } else if (key === "4") {
      closeRailContextMenu();
      activePage.value = "settings";
      event.preventDefault();
    } else if (key === "5") {
      closeRailContextMenu();
      activePage.value = "transfers";
      event.preventDefault();
    }
  }
}

function resumeGameSetup(gameUid: string) {
  pendingSetupUid.value = gameUid;
  activePage.value = "add";
}

function leaveAddGame() {
  pendingSetupUid.value = undefined;
  invalidateLocalStorageCaches();
  activePage.value = "library";
  void loadGames(true);
}

function openStore() {
  activePage.value = "store";
  void loadStore(false);
}

function findGameInStore(game: Game) {
  const keyword = game.gameKey || game.displayName;
  activePage.value = "store";
  if (storeSearch.value === keyword) {
    void loadStore(false, 1, keyword);
  } else {
    storeSearch.value = keyword;
  }
}

function openGame(game: Game, detailError = "", openCloudDrawer = false) {
  detailBackPage.value = activePage.value === "storage"
    ? "storage"
    : activePage.value === "transfers"
      ? "transfers"
      : "library";
  pendingCoverCapture.value = null;
  selectedGame.value = game;
  selectedGameError.value = detailError;
  selectedGameOpenCloudDrawer.value = openCloudDrawer;
  if (openCloudDrawer) selectedGameCloudDrawerRequestKey.value++;
  activePage.value = "detail";
  document.querySelector(".library-stage")?.scrollTo({ top: 0 });
}

function openStorage(from: "library" | "settings") {
  storageBackPage.value = from;
  activePage.value = "storage";
}

async function openStorageGame(gameUid: string) {
  let game = games.value.find((item) => item.gameUid === gameUid);
  if (!game) {
    await loadGames(true);
    game = games.value.find((item) => item.gameUid === gameUid);
  }
  if (game && activePage.value === "storage") openGame(game);
}

async function openTransferGame(gameUid: string) {
  let game = games.value.find((item) => item.gameUid === gameUid);
  if (!game) {
    await loadGames(true);
    game = games.value.find((item) => item.gameUid === gameUid);
  }
  if (game) openGame(game);
}

function openTransferStoreGame(keyword: string) {
  activePage.value = "store";
  if (storeSearch.value === keyword) {
    void loadStore(false, 1, keyword);
  } else {
    storeSearch.value = keyword;
  }
}

async function handleFooterTransferClick() {
  const completed = recentCompletedTransfer.value;
  if (!primaryTransferTask.value && completed) {
    clearRecentCompletedTransfer();
    if (completed.gameUid) {
      let game = games.value.find((item) => item.gameUid === completed.gameUid);
      if (!game) {
        await loadGames(true);
        game = games.value.find((item) => item.gameUid === completed.gameUid);
      }
      if (game) {
        openGame(game);
        return;
      }
    }
  }
  activePage.value = "transfers";
}

function finishPendingCoverCapture(captureId: string) {
  if (pendingCoverCapture.value?.captureId === captureId) pendingCoverCapture.value = null;
}

async function confirmCloudSaveBeforeQuickLaunch(game: Game): Promise<boolean> {
  if (!game.saveProfileId) return true;
  try {
    const [baiduConfig, baiduStatus] = await Promise.all([getBaiduConfig(), getBaiduStatus()]);
    if (
      appDisposed
      || !baiduConfig.checkCloudSaveOnLaunch
      || !baiduStatus.authorized
      || baiduStatus.expired
      || baiduStatus.refreshError
    ) {
      return true;
    }
    const cached = getCachedCloudSaveOverview(game.gameUid);
    let overview = cached && !cached.stale ? cached.data : null;
    if (!overview) {
      const startedStorageEpoch = getStorageCacheEpoch();
      const startedCloudEpoch = getCloudCacheEpoch();
      overview = await Promise.race([
        getCloudSaveOverview(game.gameUid).then((fetched) => {
          rememberCloudSaveOverview(game.gameUid, fetched, startedStorageEpoch, startedCloudEpoch);
          return fetched;
        }),
        new Promise<null>((resolve) => setTimeout(() => resolve(null), 2500)),
      ]);
    }
    const syncState = overview?.status.syncState;
    if (!overview || (syncState !== "cloud_ahead" && syncState !== "conflict")) {
      return true;
    }
    const prompt = syncState === "conflict"
      ? `「${game.displayName}」的本地存档与百度网盘云端存档存在冲突。\n\n点击「确定」直接用本地存档启动；点击「取消」暂不启动并前往详情页手动选择。`
      : `检测到「${game.displayName}」在百度网盘有更新的跨设备存档。\n\n点击「确定」直接用本地存档启动；点击「取消」暂不启动并前往详情页还原云端存档。`;
    return await confirmAction(prompt);
  } catch {
    return true;
  }
}

async function quickLaunch(game: Game) {
  if (appDisposed || quickLaunchPending.value.has(game.gameUid)) return;
  if (game.lifecycle !== "active") {
    openGame(game);
    return;
  }
  // 已在运行的游戏绝不再拉起第二个实例：后端最终也会拒绝，但先跳到详情页更符合
  // 预期 —— 那里能看到「运行中」和本次会话的提交进度。
  quickLaunchPending.value = new Set([...quickLaunchPending.value, game.gameUid]);
  const generation = ++quickLaunchGeneration;
  const sourcePage = activePage.value;
  const isStillCurrent = () => !appDisposed && generation === quickLaunchGeneration && activePage.value === sourcePage;
  const showResult = (failure = "", openCloudDrawer = false) => {
    if (isStillCurrent()) {
      openGame(game, failure, openCloudDrawer);
    }
  };
  try {
    try {
      if (await getGameRuntime(game.gameUid)) {
        showResult();
        return;
      }
    } catch {
    }
    if (!isStillCurrent()) return;
    const proceed = await confirmCloudSaveBeforeQuickLaunch(game);
    if (!isStillCurrent()) return;
    if (!proceed) {
      showResult("", true);
      return;
    }
    try {
      await launchGame(game.gameUid);
      showResult();
    } catch (reason) {
      showResult(String(reason));
    }
  } finally {
    const nextPending = new Set(quickLaunchPending.value);
    nextPending.delete(game.gameUid);
    quickLaunchPending.value = nextPending;
  }
}

function beginCloudOperation(cloudGame: CloudGameSummary, message: string): number {
  const generation = ++cloudOperationGeneration;
  if (cloudInstallTimer) clearTimeout(cloudInstallTimer);
  cloudInstallTimer = undefined;
  cloudOperationTaskId.value = "";
  cloudInstallUid.value = cloudGame.gameUid;
  cloudInstallProgress.value = 0;
  cloudInstallMessage.value = message;
  clearCloudInstallFeedback();
  return generation;
}

function endCloudOperation(generation = cloudOperationGeneration) {
  if (generation !== cloudOperationGeneration) return;
  cloudOperationGeneration++;
  if (cloudInstallTimer) clearTimeout(cloudInstallTimer);
  cloudInstallTimer = undefined;
  if (cloudEventWakeTimer) clearTimeout(cloudEventWakeTimer);
  cloudEventWakeTimer = undefined;
  cloudOperationWake = undefined;
  cloudOperationTaskId.value = "";
  cloudInstallUid.value = "";
  cloudInstallProgress.value = 0;
  cloudInstallMessage.value = "";
}

function cloudOperationIsCurrent(generation: number, taskId?: string): boolean {
  return !appDisposed && generation === cloudOperationGeneration && Boolean(cloudInstallUid.value)
    && (taskId === undefined || taskId === cloudOperationTaskId.value);
}

function handleMissingCloudTask(cloudGame: CloudGameSummary, generation: number, reason: unknown): boolean {
  if (!String(reason).includes("task not found")) return false;
  endCloudOperation(generation);
  showCloudInstallFeedback(cloudGame, "error", "任务记录已不存在，正在重新读取游戏状态，请确认操作结果。");
  invalidateStoreCache();
  void loadGames(true);
  if (activePage.value === "store") void loadStore(false, storePage.value);
  return true;
}

function clearCloudInstallFeedback() {
  if (cloudFeedbackTimer) clearTimeout(cloudFeedbackTimer);
  cloudFeedbackTimer = undefined;
  cloudInstallError.value = "";
  cloudInstallNotice.value = "";
  cloudFeedbackGameKey.value = "";
}

function showCloudInstallFeedback(cloudGame: CloudGameSummary, kind: "error" | "notice", message: string) {
  clearCloudInstallFeedback();
  if (appDisposed || activePage.value !== "store") return;
  cloudFeedbackGameKey.value = cloudGame.gameKey || cloudGame.gameUid;
  const text = `${cloudGame.displayName}：${message}`;
  if (kind === "error") {
    cloudInstallError.value = text;
  } else {
    cloudInstallNotice.value = text;
    cloudFeedbackTimer = setTimeout(clearCloudInstallFeedback, 5000);
  }
}

async function installAndLaunch(cloudGame: CloudGameSummary, version: CloudGameVersion) {
  if (appDisposed || cloudInstallUid.value) return;
  if (!cloudGame.executableRelativePath) {
    showCloudInstallFeedback(cloudGame, "error", "这个云端游戏缺少启动信息，请重新上传游戏本体包。");
    return;
  }
  const generation = beginCloudOperation(cloudGame, "准备下载游戏本体");
  try {
    const localGame = games.value.find((game) => game.gameKey === cloudGame.gameKey);
    const replaceExisting = cloudGame.installed || Boolean(localGame);
    if (replaceExisting && !(await confirmAction(
      `将下载“${cloudGame.displayName}”版本 ${version.versionId} 并替换本地游戏本体。\n\n` +
      "本地只保留一个版本；已配置的受保护存档会保留，其他游戏文件会被替换。安装完成后不会自动启动。\n\n确定继续吗？",
    ))) {
      endCloudOperation(generation);
      return;
    }
    if (!cloudOperationIsCurrent(generation)) return;
    const taskId = await installCloudGame(cloudGame.gameUid, cloudGame.gameKey, version.path, version.fsId, replaceExisting);
    if (!cloudOperationIsCurrent(generation)) return;
    cloudOperationTaskId.value = taskId;
    await watchCloudInstall(taskId, cloudGame, generation);
  } catch (reason) {
    if (!cloudOperationIsCurrent(generation)) return;
    endCloudOperation(generation);
    showCloudInstallFeedback(cloudGame, "error", String(reason));
  }
}

async function deleteCloudVersion(cloudGame: CloudGameSummary, version: CloudGameVersion) {
  if (appDisposed || cloudInstallUid.value) return;
  const generation = beginCloudOperation(cloudGame, "等待确认删除云端版本");
  const warning = `将永久删除百度网盘中的“${cloudGame.displayName}”版本 ${version.versionId}（${formatBytes(version.size)}）。此操作无法撤销，确定继续吗？`;
  try {
    if (!(await confirmAction(warning))) {
      endCloudOperation(generation);
      return;
    }
    if (!cloudOperationIsCurrent(generation)) return;
    if (!(await confirmAction("请再次确认：仅云端版本会被删除，本地游戏本体不会受影响。"))) {
      endCloudOperation(generation);
      return;
    }
    if (!cloudOperationIsCurrent(generation)) return;
    cloudInstallMessage.value = "准备删除云端版本";
    const taskId = await deleteRemoteBodyPackage(cloudGame.gameUid, cloudGame.gameKey, version.path, version.fsId);
    if (!cloudOperationIsCurrent(generation)) return;
    cloudOperationTaskId.value = taskId;
    await watchCloudDeletion(taskId, cloudGame, generation);
  } catch (reason) {
    if (!cloudOperationIsCurrent(generation)) return;
    endCloudOperation(generation);
    showCloudInstallFeedback(cloudGame, "error", String(reason));
  }
}

async function watchCloudDeletion(taskId: string, cloudGame: CloudGameSummary, generation = cloudOperationGeneration) {
  if (!cloudOperationIsCurrent(generation, taskId)) return;
  if (cloudInstallTimer) {
    clearTimeout(cloudInstallTimer);
    cloudInstallTimer = undefined;
  }
  cloudOperationWake = () => void watchCloudDeletion(taskId, cloudGame, generation);
  let task: AppTask;
  try {
    task = await getTask(taskId);
  } catch (reason) {
    if (!cloudOperationIsCurrent(generation, taskId)) return;
    if (handleMissingCloudTask(cloudGame, generation, reason)) return;
    cloudInstallMessage.value = `读取删除进度暂时失败，正在自动重试：${String(reason)}`;
    if (cloudInstallTimer) clearTimeout(cloudInstallTimer);
    cloudInstallTimer = setTimeout(() => void watchCloudDeletion(taskId, cloudGame, generation), 2000);
    return;
  }
  if (!cloudOperationIsCurrent(generation, taskId)) return;
  cloudInstallProgress.value = task.progress;
  cloudInstallMessage.value = task.message;
  if (task.status === "success") {
    endCloudOperation(generation);
    showCloudInstallFeedback(cloudGame, "notice", "云端版本已删除。");
    invalidateStoreCache();
    if (activePage.value === "store") await loadStore(false, storePage.value);
    return;
  }
  if (task.status === "failed" || task.status === "cancelled" || task.status === "interrupted") {
    endCloudOperation(generation);
    showCloudInstallFeedback(cloudGame, "error", task.error || task.message);
    invalidateStoreCache();
    if (activePage.value === "store") await loadStore(false, storePage.value);
    return;
  }
  if (cloudInstallTimer) clearTimeout(cloudInstallTimer);
  cloudInstallTimer = setTimeout(() => void watchCloudDeletion(taskId, cloudGame, generation), 700);
}

function formatBytes(bytes: number): string {
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  if (bytes < 1024 * 1024 * 1024) return `${(bytes / 1024 / 1024).toFixed(1)} MB`;
  return `${(bytes / 1024 / 1024 / 1024).toFixed(2)} GB`;
}

async function watchCloudInstall(taskId: string, cloudGame: CloudGameSummary, generation = cloudOperationGeneration) {
  if (!cloudOperationIsCurrent(generation, taskId)) return;
  if (cloudInstallTimer) {
    clearTimeout(cloudInstallTimer);
    cloudInstallTimer = undefined;
  }
  cloudOperationWake = () => void watchCloudInstall(taskId, cloudGame, generation);
  let task: AppTask;
  try {
    task = await getTask(taskId);
  } catch (reason) {
    if (!cloudOperationIsCurrent(generation, taskId)) return;
    if (handleMissingCloudTask(cloudGame, generation, reason)) return;
    cloudInstallMessage.value = `读取安装进度暂时失败，正在自动重试：${String(reason)}`;
    if (cloudInstallTimer) clearTimeout(cloudInstallTimer);
    cloudInstallTimer = setTimeout(() => void watchCloudInstall(taskId, cloudGame, generation), 2000);
    return;
  }
  if (!cloudOperationIsCurrent(generation, taskId)) return;
  cloudInstallProgress.value = task.progress;
  cloudInstallMessage.value = task.message;
  if (task.status === "success") {
    endCloudOperation(generation);
    const cleanupPending = (task.result as { cleanupPending?: boolean } | undefined)?.cleanupPending === true;
    showCloudInstallFeedback(cloudGame, "notice", cleanupPending
      ? "安装已提交，但旧文件清理尚未完成。请重启 GameSaver 完成恢复后再操作该游戏。"
      : "安装完成，游戏已加入游戏库。可以从游戏库手动启动。");
    invalidateStoreCache();
    await loadGames(true);
    if (activePage.value === "store") await loadStore(false, storePage.value);
    return;
  }
  if (task.status === "failed" || task.status === "cancelled" || task.status === "interrupted") {
    endCloudOperation(generation);
    showCloudInstallFeedback(cloudGame, "error", task.error || task.message);
    await loadGames(true);
    invalidateStoreCache();
    if (activePage.value === "store") await loadStore(false, storePage.value);
    return;
  }
  if (cloudInstallTimer) clearTimeout(cloudInstallTimer);
  cloudInstallTimer = setTimeout(() => void watchCloudInstall(taskId, cloudGame, generation), 700);
}

async function finishAddGame(completedGame?: Game) {
  pendingSetupUid.value = undefined;
  invalidateLocalStorageCaches();
  activePage.value = "library";
  activeView.value = "all";
  librarySearch.value = "";
  // 必须 force：添加流程刚改过列表，缓存守卫会把新游戏挡住。
  await loadGames(true);
  if (completedGame && !games.value.some((game) => game.gameUid === completedGame.gameUid)) {
    await loadGames(true);
  }
}
</script>

<template>
  <main class="steam-shell">
    <header class="steam-topbar">
      <div class="steam-topbar-left">
        <button class="steam-brand" type="button" title="回到游戏库" @click="activePage = 'library'">
          <span class="steam-brand-icon" aria-hidden="true">
            <svg viewBox="0 0 256 256" xmlns="http://www.w3.org/2000/svg">
              <path d="M86 71h57v36l20-13 20 13V76c18 5 31 20 36 40l12 44c5 20-6 36-23 36-11 0-19-5-28-14l-17-16c-4-4-8-6-14-6h-42c-6 0-10 2-14 6l-17 16c-9 9-17 14-28 14-17 0-28-16-23-36l12-44c7-28 24-45 49-45Z" fill="#FBBF24"/>
              <path d="M75 99h14v15h15v14H89v15H75v-15H60v-14h15Z" fill="#23160A"/>
              <circle cx="170" cy="128" r="9.5" fill="#23160A"/>
              <circle cx="196" cy="120" r="9.5" fill="#23160A"/>
            </svg>
          </span>
          <span class="steam-brand-name">GameSaver</span>
          <span class="legacy-v1-badge">v1 旧版</span>
        </button>

        <nav class="steam-primary-nav" aria-label="主导航">
          <button class="steam-nav-tab" :class="{ active: activePage === 'library' || activePage === 'detail' }" type="button" @click="activePage = 'library'">
            <Library :size="17" />
            <span>游戏库</span>
          </button>
          <button class="steam-nav-tab" :class="{ active: activePage === 'store' }" type="button" @click="openStore">
            <CloudDownload :size="17" />
            <span>游戏商店</span>
          </button>
        </nav>
      </div>

      <div class="steam-topbar-right">
        <button
          v-if="elevationStatus && !elevationStatus.isAdmin && elevationStatus.canRestartAsAdmin"
          class="steam-admin-chip"
          type="button"
          :disabled="elevationLoading"
          title="当前未以管理员模式运行，ETW 存档学习和部分本体操作可能受限。点击以管理员权限重启。"
          @click="restartWithAdmin"
        >
          <ShieldCheck :size="14" />
          <span>{{ elevationLoading ? "正在提权重启..." : "非管理员 · 提权重启" }}</span>
        </button>
        <span
          v-else-if="elevationStatus && !elevationStatus.isAdmin"
          class="steam-admin-chip"
          title="当前未以管理员模式运行，ETW 存档学习和部分本体操作可能受限。"
        >
          <AlertTriangle :size="14" />
          <span>非管理员模式</span>
        </span>

        <button
          class="steam-util-button"
          :class="{ active: activePage === 'storage' }"
          type="button"
          title="查看游戏库存储空间占用"
          @click="openStorage('library')"
        >
          <HardDrive :size="16" />
          <span>存储</span>
        </button>
        <button
          class="steam-util-button"
          :class="{ active: activePage === 'settings' }"
          type="button"
          title="GameSaver 平台设置"
          @click="activePage = 'settings'"
        >
          <Settings :size="16" />
          <span>设置</span>
        </button>
      </div>
    </header>

    <section class="content-area steam-viewport" :class="{ 'is-library-split': isLibrarySplit }">
      <div v-if="isLibrarySplit" class="library-split">
        <aside class="library-rail" aria-label="游戏列表">
          <div class="rail-top">
            <button
              class="rail-home-button"
              :class="{ active: activePage === 'library' }"
              type="button"
              @click="activePage = 'library'"
            >
              <LayoutGrid :size="16" />
              <span>游戏库主页</span>
              <span class="rail-home-count">{{ games.length }}</span>
            </button>

            <label class="rail-search">
              <Search :size="14" />
              <input v-model="librarySearch" type="search" placeholder="筛选游戏..." aria-label="搜索游戏" />
            </label>

            <div class="rail-filter-row">
              <div class="rail-segment" role="tablist" aria-label="游戏库视图">
                <button
                  class="rail-segment-btn"
                  :class="{ active: activeView === 'all' }"
                  type="button"
                  role="tab"
                  :aria-selected="activeView === 'all'"
                  @click="activeView = 'all'"
                >
                  可启动 {{ readyGameCount }}
                </button>
                <button
                  class="rail-segment-btn"
                  :class="{ active: activeView === 'attention' }"
                  type="button"
                  role="tab"
                  :aria-selected="activeView === 'attention'"
                  @click="activeView = 'attention'"
                >
                  <i v-if="attentionGameCount > 0" class="rail-segment-dot" aria-hidden="true"></i>
                  需处理 {{ attentionGameCount }}
                </button>
              </div>
              <button
                class="rail-refresh-btn"
                type="button"
                :disabled="loading"
                title="刷新游戏库"
                aria-label="刷新游戏库"
                @click="loadGames(true)"
              >
                <RefreshCw :size="14" :class="{ spin: loading }" />
              </button>
            </div>
          </div>

          <div class="rail-list-wrap" @scroll="closeRailContextMenu">
            <div v-if="loading && !gamesLoaded" class="rail-empty">正在读取游戏...</div>
            <div v-else-if="!filteredGames.length" class="rail-empty">{{ libraryEmptyTitle }}</div>
            <ul v-else class="rail-list">
              <li v-for="game in filteredGames" :key="game.gameUid">
                <button
                  class="rail-item"
                  :class="{
                    selected: activePage === 'detail' && selectedGame?.gameUid === game.gameUid,
                    'is-running': runningGameUids.has(game.gameUid),
                    'is-context-target': railContextMenu?.game.gameUid === game.gameUid,
                  }"
                  type="button"
                  :title="`${game.displayName}（双击启动 · 右键更多操作）`"
                  @click="openGame(game)"
                  @dblclick.prevent="handleRailDoubleClick(game)"
                  @contextmenu.prevent.stop="openRailContextMenu($event, game)"
                >
                  <span class="rail-item-thumb">
                    <img
                      v-if="coverUrls[game.gameUid]"
                      :src="coverUrls[game.gameUid]"
                      :alt="`${game.displayName} 缩略图`"
                      loading="lazy"
                      @error="delete coverUrls[game.gameUid]"
                    />
                    <Gamepad2 v-else :size="13" />
                  </span>
                  <span class="rail-item-title">{{ game.displayName }}</span>
                  <span class="rail-item-indicators">
                    <i v-if="runningGameUids.has(game.gameUid)" class="rail-dot rail-dot-running" title="运行中"></i>
                    <i v-else-if="syncingGameUids.has(game.gameUid)" class="rail-dot rail-dot-syncing" title="云存档同步中"></i>
                    <i v-if="unsyncedGameUids.has(game.gameUid)" class="rail-dot rail-dot-danger" title="存档未同步"></i>
                    <i v-else-if="needsStoreUpload(game)" class="rail-dot rail-dot-warn" title="待上传商店"></i>
                    <i v-else-if="gameStatusLabel(game) !== '可启动'" class="rail-dot rail-dot-warn" :title="gameStatusLabel(game)"></i>
                  </span>
                </button>
              </li>
            </ul>
          </div>
        </aside>

        <div class="library-stage">
          <div v-if="elevationError" class="admin-banner admin-banner-error" role="alert"><div class="admin-banner-icon"><AlertTriangle :size="18" /></div><div class="admin-banner-copy"><strong>应用权限检测或重启失败</strong><span>{{ elevationError }}</span></div></div>

          <GameDetailPage
            v-if="activePage === 'detail' && selectedGame"
            :key="selectedGame.gameUid"
            :game="selectedGame"
            :cover-url="selectedGame ? coverUrls[selectedGame.gameUid] : ''"
            :initial-error="selectedGameError"
            :initial-open-cloud-drawer="selectedGameOpenCloudDrawer"
            :cloud-drawer-request-key="selectedGameCloudDrawerRequestKey"
            :pending-cover-capture="pendingCoverCapture"
            @back="activePage = detailBackPage"
            @settings="activePage = 'settings'"
            @resume-setup="resumeGameSetup(selectedGame.gameUid)"
            @find-in-store="findGameInStore(selectedGame)"
            @refresh="loadGames(true)"
            @capture-handled="finishPendingCoverCapture"
          />

          <div v-else class="library-home page-enter">
            <header class="shelf-header">
              <div class="shelf-heading">
                <h1>{{ pageTitle }}</h1>
                <span class="shelf-count-pill">{{ filteredGames.length }} 款</span>
                <span v-if="refreshing" class="library-refreshing" role="status"><span class="loader loader-inline"></span>正在刷新</span>
              </div>

              <div class="shelf-controls">
                <div class="shelf-sort">
                  <label for="library-sort-select" class="sort-label">排序</label>
                  <select id="library-sort-select" v-model="activeSort" class="sort-select" aria-label="游戏排序方式">
                    <option value="activity">最近活跃（游玩/添加）</option>
                    <option value="last_played">最近游玩优先</option>
                    <option value="newest_added">最新添加优先</option>
                    <option value="name_asc">游戏名称 (A-Z)</option>
                    <option value="oldest_added">最早添加优先</option>
                  </select>
                </div>
              </div>
            </header>

            <div v-if="loading && !gamesLoaded" class="state-panel"><span class="loader"></span><strong>正在加载游戏库</strong></div>
            <div v-else-if="error && !gamesLoaded" class="state-panel error-state"><strong>游戏库加载失败</strong><p>{{ error }}</p><button type="button" @click="loadGames(true)">重试</button></div>
            <div v-else>
              <div v-if="refreshingError" class="library-refresh-error" role="alert"><AlertTriangle :size="16" /><span>{{ error }}</span><button type="button" @click="loadGames(true)">重试</button></div>
              <div v-if="!filteredGames.length" class="state-panel empty-state">
                <div class="empty-icon"><Gamepad2 :size="28" /></div>
                <strong>{{ libraryEmptyTitle }}</strong>
                <p>{{ libraryEmptyDescription }}</p>
                <button v-if="!games.length || activeView === 'all'" class="primary-button" type="button" @click="openAddGame"><Plus :size="17" /> 添加游戏</button>
                <button v-else-if="activeView === 'attention' && readyGameCount > 0" type="button" @click="activeView = 'all'">查看可启动游戏</button>
              </div>
              <div v-else class="steam-game-grid">
                <article
                  v-for="game in filteredGames"
                  :key="game.gameUid"
                  class="steam-game-card"
                  :class="{ 'is-running': runningGameUids.has(game.gameUid) }"
                  tabindex="0"
                  @click="openGame(game)"
                  @keyup.enter="openGame(game)"
                >
                  <div class="steam-card-cover">
                    <img
                      v-if="coverUrls[game.gameUid]"
                      :src="coverUrls[game.gameUid]"
                      :alt="`${game.displayName} 封面`"
                      loading="lazy"
                      @error="delete coverUrls[game.gameUid]"
                    />
                    <div v-else class="cover-placeholder"><Gamepad2 :size="34" /></div>
                    <div
                      v-if="runningGameUids.has(game.gameUid) || syncingGameUids.has(game.gameUid) || needsStoreUpload(game) || unsyncedGameUids.has(game.gameUid)"
                      class="steam-card-badges"
                    >
                      <span v-if="runningGameUids.has(game.gameUid)" class="cover-pill cover-pill-running"><i></i>运行中</span>
                      <span v-else-if="syncingGameUids.has(game.gameUid)" class="cover-pill cover-pill-syncing"><i></i>同步中</span>
                      <span v-if="needsStoreUpload(game)" class="cover-pill cover-pill-upload">待上传商店</span>
                      <span v-if="unsyncedGameUids.has(game.gameUid)" class="cover-pill cover-pill-warn" title="最近一次自动同步存档失败，可在传输中心重试">存档未同步</span>
                    </div>
                  </div>
                  <div class="steam-card-body">
                    <h2 class="steam-card-title" :title="game.displayName">{{ game.displayName }}</h2>
                    <div class="steam-card-footer">
                      <div class="steam-card-meta">
                        <span class="steam-card-status" :class="{ 'is-attention': gameStatusLabel(game) !== '可启动' }">{{ gameStatusLabel(game) }}</span>
                        <span v-if="game.lifecycle === 'active' && !game.saveProfileId" class="steam-card-sub is-unprotected">· 未保护</span>
                      </div>
                      <button
                        v-if="activeView === 'attention' && !runningGameUids.has(game.gameUid)"
                        class="steam-card-play is-manage"
                        type="button"
                        @click.stop="openGame(game)"
                        @keyup.enter.stop
                      >
                        处理
                      </button>
                      <button
                        v-else
                        class="steam-card-play"
                        type="button"
                        :disabled="runningGameUids.has(game.gameUid) || syncingGameUids.has(game.gameUid) || quickLaunchPending.has(game.gameUid)"
                        @click.stop="quickLaunch(game)"
                        @keyup.enter.stop
                      >
                        <Play v-if="!runningGameUids.has(game.gameUid) && !syncingGameUids.has(game.gameUid) && !quickLaunchPending.has(game.gameUid)" :size="12" />
                        <span>{{ runningGameUids.has(game.gameUid) ? "运行中" : syncingGameUids.has(game.gameUid) ? "同步中..." : quickLaunchPending.has(game.gameUid) ? "启动中..." : "启动" }}</span>
                      </button>
                    </div>
                  </div>
                </article>
              </div>
            </div>
          </div>
        </div>
      </div>

      <template v-else>
        <div v-if="elevationError" class="admin-banner admin-banner-error" role="alert"><div class="admin-banner-icon"><AlertTriangle :size="18" /></div><div class="admin-banner-copy"><strong>应用权限检测或重启失败</strong><span>{{ elevationError }}</span></div></div>
        <header v-if="activePage === 'store'" class="store-topbar">
          <h1>游戏商店</h1>
          <label class="search-box">
            <Search :size="17" />
            <input v-model="storeSearch" type="search" placeholder="搜索云端游戏" aria-label="搜索云端游戏" />
          </label>
        </header>

        <AddGameWizard v-if="activePage === 'add'" :game-uid="pendingSetupUid" @pending="pendingSetupUid = $event" @back="leaveAddGame" @completed="finishAddGame" />
        <GameStorePage v-else-if="activePage === 'store'" :games="cloudGames" :pending-store-upload-keys="pendingStoreUploadKeys" :search="storeSearch" :loading="storeLoading" :loaded="storeLoaded" :syncing="storeSyncing" :load-error="storeError" :install-uid="cloudInstallUid" :install-progress="cloudInstallProgress" :install-message="cloudInstallMessage" :install-error="cloudInstallError" :install-notice="cloudInstallNotice" :feedback-game-key="cloudFeedbackGameKey" :page="storePage" :page-size="STORE_PAGE_SIZE" :total-count="storeTotalCount" :total-pages="storeTotalPages" :has-more="storeHasMore" @install="installAndLaunch" @delete-version="deleteCloudVersion" @retry="refreshStore" @refresh="refreshStore" @page-change="changeStorePage" />
        <TransferCenter v-else-if="activePage === 'transfers'" :games="games" :cloud-games="cloudGames" @open-game="openTransferGame" @open-store-game="openTransferStoreGame" />
        <PlatformSettings v-else-if="activePage === 'settings'" @storage="openStorage('settings')" />
        <LibraryStoragePage v-else-if="activePage === 'storage'" :games="games" :cover-urls="coverUrls" :running-game-uids="runningGameUids" @back="activePage = storageBackPage" @open-game="openStorageGame" @refresh-library="loadGames(true)" />
      </template>
    </section>

    <footer class="steam-footer">
      <div class="steam-footer-left">
        <button class="steam-add-button" :class="{ active: activePage === 'add' }" type="button" @click="openAddGame">
          <Plus :size="16" />
          <span>添加游戏</span>
        </button>
      </div>

      <button
        class="steam-transfer-bar"
        :class="{
          active: activePage === 'transfers',
          'is-busy': activeTransferCount > 0,
          'is-completed': activeTransferCount === 0 && Boolean(recentCompletedTransfer),
          'has-alert': activeTransferCount === 0 && !recentCompletedTransfer && syncAttentionCount > 0,
        }"
        type="button"
        :title="recentCompletedTransfer && activeTransferCount === 0 ? '点击查看对应游戏或传输记录' : '打开下载与传输中心'"
        @click="handleFooterTransferClick"
      >
        <CheckCircle2 v-if="activeTransferCount === 0 && recentCompletedTransfer" :size="15" />
        <CloudUpload v-else :size="15" />
        <template v-if="primaryTransferTask">
          <span class="steam-transfer-bar-text">{{ primaryTransferLabel }}</span>
          <span class="steam-transfer-bar-track" aria-hidden="true">
            <span :style="{ width: `${primaryTransferTask.progress}%` }"></span>
          </span>
          <span class="steam-transfer-bar-pct">{{ primaryTransferTask.progress }}%</span>
        </template>
        <template v-else-if="recentCompletedTransfer">
          <span class="steam-transfer-bar-text">{{ recentCompletedTransfer.label }}</span>
          <span class="steam-transfer-bar-cta">{{ recentCompletedTransfer.gameUid ? "前往游戏" : "查看记录" }}</span>
        </template>
        <template v-else-if="syncAttentionCount > 0">
          <span class="steam-transfer-bar-text">{{ syncAttentionCount }} 个游戏存档未能同步到网盘 · 点击处理</span>
        </template>
        <template v-else>
          <span class="steam-transfer-bar-text">下载与传输</span>
        </template>
      </button>

      <div class="steam-footer-right">
        <span v-if="runningGameCount > 0" class="steam-running-pill"><i></i>{{ runningGameCount }} 个游戏运行中</span>
        <span class="steam-status-pill"><i></i>本地优先</span>
      </div>
    </footer>

    <div
      v-if="railContextMenu"
      class="rail-context-menu"
      role="menu"
      :style="{ left: `${railContextMenu.x}px`, top: `${railContextMenu.y}px` }"
      @click.stop
      @contextmenu.prevent
    >
      <div class="rail-context-header">{{ railContextMenu.game.displayName }}</div>
      <button
        v-if="gameStatusLabel(railContextMenu.game) === '可启动'"
        class="rail-context-item is-primary"
        type="button"
        role="menuitem"
        :disabled="runningGameUids.has(railContextMenu.game.gameUid) || syncingGameUids.has(railContextMenu.game.gameUid) || quickLaunchPending.has(railContextMenu.game.gameUid)"
        @click="quickLaunch(railContextMenu.game); closeRailContextMenu()"
      >
        <Play :size="14" />
        <span>{{ runningGameUids.has(railContextMenu.game.gameUid) ? "正在运行" : syncingGameUids.has(railContextMenu.game.gameUid) ? "云存档同步中..." : quickLaunchPending.has(railContextMenu.game.gameUid) ? "正在启动..." : "启动游戏" }}</span>
      </button>
      <button
        class="rail-context-item"
        type="button"
        role="menuitem"
        @click="openGame(railContextMenu.game); closeRailContextMenu()"
      >
        <Gamepad2 :size="14" />
        <span>{{ gameStatusLabel(railContextMenu.game) === "可启动" ? "查看详情与存档" : "查看并处理" }}</span>
      </button>
      <div class="rail-context-divider"></div>
      <button
        class="rail-context-item"
        type="button"
        role="menuitem"
        @click="openGameManagedFolder(railContextMenu.game)"
      >
        <FolderOpen :size="14" />
        <span>打开本体目录</span>
      </button>
      <button
        class="rail-context-item"
        type="button"
        role="menuitem"
        @click="findGameInStore(railContextMenu.game); closeRailContextMenu()"
      >
        <Search :size="14" />
        <span>在游戏商店中查找</span>
      </button>
      <button
        class="rail-context-item"
        type="button"
        role="menuitem"
        @click="openRailRename(railContextMenu.game)"
      >
        <Pencil :size="14" />
        <span>重命名游戏</span>
      </button>
    </div>

    <div v-if="railRenameGame" class="modal-backdrop" @click.self="closeRailRename">
      <form class="steam-quick-rename-dialog" @submit.prevent="submitRailRename">
        <div class="steam-quick-rename-header">
          <h3>重命名游戏</h3>
          <button class="icon-button" type="button" aria-label="关闭" :disabled="railRenameSaving" @click="closeRailRename">
            <X :size="16" />
          </button>
        </div>
        <p class="steam-quick-rename-hint">仅修改显示名称，不会改动本地目录或云端标识。</p>
        <input
          ref="railRenameInputRef"
          v-model="railRenameValue"
          class="steam-quick-rename-input"
          type="text"
          maxlength="120"
          placeholder="输入新的游戏名称"
          :disabled="railRenameSaving"
        />
        <p v-if="railRenameError" class="error-message steam-quick-rename-error" role="alert">{{ railRenameError }}</p>
        <div class="steam-quick-rename-actions">
          <button class="secondary-button" type="button" :disabled="railRenameSaving" @click="closeRailRename">取消</button>
          <button class="primary-button" type="submit" :disabled="railRenameSaving || !railRenameValue.trim()">
            {{ railRenameSaving ? "保存中..." : "保存名称" }}
          </button>
        </div>
      </form>
    </div>

    <div v-if="toasts.length" class="toast-stack" aria-live="polite" aria-atomic="false">
      <div v-for="toast in toasts" :key="toast.id" class="toast-item" :class="`is-${toast.kind}`" role="status">
        <CheckCircle2 v-if="toast.kind === 'success'" :size="16" class="toast-icon" />
        <AlertTriangle v-else-if="toast.kind === 'warning' || toast.kind === 'error'" :size="16" class="toast-icon" />
        <Info v-else :size="16" class="toast-icon" />
        <span class="toast-text">{{ toast.message }}</span>
        <button
          v-if="toast.actionLabel && toast.onAction"
          class="toast-action-btn"
          type="button"
          @click="toast.onAction(); toastState.dismissToast(toast.id)"
        >
          {{ toast.actionLabel }}
        </button>
        <button class="toast-close-btn" type="button" aria-label="关闭提示" @click="toastState.dismissToast(toast.id)">
          <X :size="14" />
        </button>
      </div>
    </div>
  </main>
</template>

<style scoped>
.library-header-actions { display: flex; align-items: center; flex-wrap: wrap; gap: 10px; }
.legacy-v1-badge {
  margin-left: 6px;
  padding: 2px 6px;
  border-radius: 5px;
  font-size: 10px;
  font-weight: 700;
  letter-spacing: 0.02em;
  color: #fde68a;
  background: rgba(245, 158, 11, 0.2);
  border: 1px solid rgba(245, 158, 11, 0.48);
}
</style>
