<script setup lang="ts">
import { computed, onUnmounted, ref, type Component } from "vue";
import { ArrowUpRight, CheckCircle2, CloudDownload, CloudUpload, History, LoaderCircle, Play, RefreshCw, RotateCcw, Search, Trash2, XCircle } from "@lucide/vue";
import { cancelTask, confirmAction, deleteRemoteBodyPackage, deleteTasks, downloadGameBodyPackage, installCloudGame, repairCloudBodyManifest, retryGameBodyUpdate, retryGameRemoval, startRestoreCloudSaveTask, startUploadSaveVersionTask, type AppTask, type CloudGameSummary, type TaskCategory, uploadGameBodyPackage } from "../api";
import type { Game } from "../domain/game";
import { taskCancelHint, taskCategoryOf, taskPolicyOf, useTaskFeed } from "../taskFeed";
import { showToast } from "../toast";

const props = defineProps<{ games: Game[]; cloudGames: CloudGameSummary[] }>();
const emit = defineEmits<{
  openGame: [gameUid: string];
  openStoreGame: [keyword: string];
}>();

// 任务数据来自全应用共享的任务流：后端推送 `task-changed`，轮询只作兜底。此前
// 这里自建 700ms 定时器，与 App.vue 的根轮询各拉一遍同一份 `listTasks`。
const taskFeed = useTaskFeed();
const tasks = taskFeed.tasks;
const loading = taskFeed.loading;
const refresh = taskFeed.refresh;
// 这里只放操作（取消/重试/删除）产生的错误；读取失败由任务流自己持有，两者合并展示。
const actionError = ref("");
const actionNotice = ref("");
const error = computed(() => actionError.value || taskFeed.error.value);
const cancelling = ref("");
const retrying = ref("");
const deleting = ref("");
const searchQuery = ref("");
const sortMode = ref<"newest" | "oldest" | "status" | "game">("newest");
const statusFilter = ref<"all" | "active" | "success" | "failed" | "cancelled" | "interrupted">("all");

// 是否进入列表由后端的分类策略决定（`taskFeed.ts`），不再枚举任务类型。
const allTransferTasks = computed(() => tasks.value.filter((task) => taskPolicyOf(task).visible));

const transferTasks = computed(() => {
  const keyword = searchQuery.value.trim().toLocaleLowerCase();
  const filtered = allTransferTasks.value.filter((task) => {
    if (statusFilter.value === "active" && !isActive(task)) return false;
    if (statusFilter.value !== "all" && statusFilter.value !== "active" && task.status !== statusFilter.value) return false;
    if (keyword) {
      const hay = `${gameName(task.gameUid)} ${taskTitle(task)} ${task.message || ""} ${task.error || ""}`.toLocaleLowerCase();
      if (!hay.includes(keyword)) return false;
    }
    return true;
  });
  return [...filtered].sort((left, right) => {
    if (sortMode.value === "status") {
      return statusRank(left) - statusRank(right) || compareCreatedAt(right, left);
    }
    if (sortMode.value === "game") {
      return gameName(left.gameUid).localeCompare(gameName(right.gameUid), "zh-CN") || compareCreatedAt(right, left);
    }
    return (isActive(left) ? 0 : 1) - (isActive(right) ? 0 : 1)
      || (sortMode.value === "oldest" ? compareCreatedAt(left, right) : compareCreatedAt(right, left));
  });
});

const activeCount = computed(() => allTransferTasks.value.filter(isActive).length);
const failedCount = computed(() => allTransferTasks.value.filter((task) => task.status === "failed" || task.status === "interrupted").length);
const successCount = computed(() => allTransferTasks.value.filter((task) => task.status === "success").length);
const finishedTransferTasks = computed(() => allTransferTasks.value.filter((task) => !isActive(task)));
const retryableFailedTasks = computed(() =>
  allTransferTasks.value.filter(
    (task) => (task.status === "failed" || task.status === "interrupted") && Boolean(task.retry),
  ),
);
const activeDisplayTasks = computed(() => transferTasks.value.filter(isActive));
const historyDisplayTasks = computed(() => transferTasks.value.filter((task) => !isActive(task)));
const filterOptions = computed(() => [
  { key: "all" as const, label: "全部", count: allTransferTasks.value.length },
  { key: "active" as const, label: "进行中", count: activeCount.value },
  { key: "success" as const, label: "已完成", count: successCount.value },
  { key: "failed" as const, label: "失败", count: allTransferTasks.value.filter((t) => t.status === "failed").length },
  { key: "interrupted" as const, label: "异常中断", count: allTransferTasks.value.filter((t) => t.status === "interrupted").length },
  { key: "cancelled" as const, label: "已取消", count: allTransferTasks.value.filter((t) => t.status === "cancelled").length },
]);

async function cancel(task: AppTask) {
  // 不可取消的任务不提供入口（见 `taskPolicyOf`），这里再兜一次，避免误触。
  if (!isActive(task) || !taskPolicyOf(task).cancellable || cancelling.value) return;
  if (!(await confirmAction(taskCancelHint(task)))) return;
  cancelling.value = task.taskId;
  try {
    await cancelTask(task.taskId);
    await refresh();
  } catch (reason) {
    actionError.value = String(reason);
  } finally {
    cancelling.value = "";
  }
}

async function submitRetryTask(task: AppTask, confirmReplace: boolean): Promise<boolean> {
  const retryInfo = task.retry;
  if (!retryInfo) throw new Error("该任务缺少可重试参数");
  let newTaskId = "";
  if (retryInfo.operation === "upload_game_body_package" && retryInfo.versionId) {
    newTaskId = await uploadGameBodyPackage(retryInfo.gameUid, retryInfo.versionId);
  } else if (retryInfo.operation === "install_cloud_game" && retryInfo.remotePath) {
    const localGame = props.games.find((game) => retryInfo.gameKey
      ? game.gameKey === retryInfo.gameKey : game.gameUid === retryInfo.gameUid);
    const replaceExisting = Boolean(localGame);
    if (replaceExisting && confirmReplace && !(await confirmAction(
      `重试将重新下载并替换“${localGame!.displayName}”的本地游戏本体。已配置的受保护存档会保留，其他游戏文件会被替换。确定继续吗？`,
    ))) return false;
    newTaskId = await installCloudGame(retryInfo.gameUid, retryInfo.gameKey, retryInfo.remotePath, retryInfo.remoteFsId, replaceExisting);
  } else if (retryInfo.operation === "download_game_body_package" && retryInfo.remotePath) {
    newTaskId = await downloadGameBodyPackage(retryInfo.gameUid, retryInfo.remotePath, retryInfo.remoteFsId);
  } else if (retryInfo.operation === "delete_remote_body_package" && retryInfo.remotePath) {
    if (!retryInfo.gameKey) throw new Error("该删除任务缺少云端游戏标识，无法重试");
    newTaskId = await deleteRemoteBodyPackage(retryInfo.gameUid, retryInfo.gameKey, retryInfo.remotePath, retryInfo.remoteFsId);
  } else if (retryInfo.operation === "repair_cloud_body_manifest") {
    newTaskId = await repairCloudBodyManifest(retryInfo.gameUid);
  } else if (retryInfo.operation === "retry_game_removal") {
    newTaskId = await retryGameRemoval(retryInfo.gameUid);
  } else if (retryInfo.operation === "retry_game_body_update") {
    newTaskId = await retryGameBodyUpdate(retryInfo.gameUid);
  } else if (retryInfo.operation === "sync_cloud_save" && retryInfo.versionId) {
    newTaskId = await startUploadSaveVersionTask(retryInfo.gameUid, retryInfo.versionId);
  } else if (retryInfo.operation === "restore_cloud_save" && retryInfo.versionId) {
    newTaskId = await startRestoreCloudSaveTask(retryInfo.gameUid, retryInfo.versionId);
  } else {
    throw new Error("该任务缺少可重试参数");
  }
  if (newTaskId && newTaskId !== task.taskId) {
    try {
      await deleteTasks([task.taskId]);
    } catch (reason) {
      // 新任务已经创建并会继续执行；旧记录清理失败不应让用户误以为重试没有启动。
      actionError.value = `重试已启动，但旧任务记录清理失败：${String(reason)}`;
    }
  }
  return true;
}

async function retry(task: AppTask) {
  if (!task.retry || retrying.value) return;
  retrying.value = task.taskId;
  actionError.value = "";
  actionNotice.value = "";
  try {
    await submitRetryTask(task, true);
    await refresh();
  } catch (reason) {
    actionError.value = String(reason);
  } finally {
    retrying.value = "";
  }
}

function focusAttentionTasks() {
  if (failedCount.value === 0) {
    statusFilter.value = "all";
    return;
  }
  const hasFailed = allTransferTasks.value.some((task) => task.status === "failed");
  statusFilter.value = hasFailed ? "failed" : "interrupted";
}

function selectBatchRetryCandidates(candidates: AppTask[]): { selected: AppTask[]; skippedDuplicates: number } {
  const ordered = [...candidates].sort((left, right) => compareCreatedAt(right, left));
  const seenCloudSyncGames = new Set<string>();
  const selected: AppTask[] = [];
  let skippedDuplicates = 0;
  for (const task of ordered) {
    if (task.retry?.operation === "sync_cloud_save" && task.retry.gameUid) {
      if (seenCloudSyncGames.has(task.retry.gameUid)) {
        skippedDuplicates++;
        continue;
      }
      seenCloudSyncGames.add(task.retry.gameUid);
    }
    selected.push(task);
  }
  return { selected, skippedDuplicates };
}

async function retryAllFailed() {
  const { selected: candidates, skippedDuplicates } = selectBatchRetryCandidates(retryableFailedTasks.value);
  if (!candidates.length || retrying.value) return;
  const hasReplaceInstall = candidates.some((task) => {
    const info = task.retry;
    if (info?.operation !== "install_cloud_game") return false;
    return props.games.some((game) => info.gameKey ? game.gameKey === info.gameKey : game.gameUid === info.gameUid);
  });
  const duplicateHint = skippedDuplicates > 0 ? `（同一游戏的多条云同步失败记录将仅重试最新 1 条，自动跳过 ${skippedDuplicates} 条旧记录）` : "";
  const confirmMessage = hasReplaceInstall
    ? `将批量重试 ${candidates.length} 项失败或中断的任务${duplicateHint}（包含会替换本地游戏本体的云端安装，受保护存档仍会保留）。确定继续吗？`
    : `将批量重试 ${candidates.length} 项失败或中断的任务${duplicateHint}。确定继续吗？`;
  if (!(await confirmAction(confirmMessage))) return;

  retrying.value = "all";
  actionError.value = "";
  actionNotice.value = "";
  let started = 0;
  const failures: string[] = [];
  try {
    for (const task of candidates) {
      try {
        if (await submitRetryTask(task, false)) started++;
      } catch (reason) {
        failures.push(`${gameName(task.gameUid)}（${taskTitle(task)}）：${String(reason)}`);
      }
    }
    await refresh();
    if (started > 0) {
      const skipSuffix = skippedDuplicates > 0 ? `，已跳过 ${skippedDuplicates} 条同游戏旧同步记录` : "";
      actionNotice.value = `已重新提交 ${started} 项失败任务${skipSuffix}。`;
      showToast(`已重新提交 ${started} 项失败任务`, { kind: "success" });
    }
    if (failures.length) {
      actionError.value = `以下任务重试失败：${failures.join("；")}`;
      showToast(`有 ${failures.length} 项任务重试失败`, { kind: "error" });
    }
  } finally {
    retrying.value = "";
  }
}

async function removeTask(task: AppTask) {
  if (isActive(task) || deleting.value) return;
  if (!(await confirmAction(`只删除“${taskTitle(task)}”的任务记录，不会删除游戏本体或云端文件。确定删除吗？`))) return;
  deleting.value = task.taskId;
  actionError.value = "";
  try {
    await deleteTasks([task.taskId]);
    await refresh();
  } catch (reason) {
    actionError.value = String(reason);
  } finally {
    deleting.value = "";
  }
}

async function clearFinished() {
  const ids = finishedTransferTasks.value.map((task) => task.taskId);
  if (!ids.length || deleting.value) return;
  if (!(await confirmAction(`将删除 ${ids.length} 条已结束的传输记录，不会删除游戏本体或云端文件。确定继续吗？`))) return;
  deleting.value = "all";
  actionError.value = "";
  try {
    await deleteTasks(ids);
    await refresh();
  } catch (reason) {
    actionError.value = String(reason);
  } finally {
    deleting.value = "";
  }
}

function isActive(task: AppTask): boolean {
  return task.status === "pending" || task.status === "running";
}

/**
 * 游戏会话没有「百分比」可言——整场会话期间它一直停在 10%。挂一条几小时不动的
 * 进度条看起来像卡死，所以这一类改用一个静止的状态词。
 */
function isSessionTask(task: AppTask): boolean {
  return taskCategoryOf(task) === "session";
}

/**
 * 类型 → 标题。缺失时回退到分类级标题，不会再像以前那样把没列出的类型一律
 * 显示成「修复云端清单」。
 */
const TASK_TITLES: Record<string, string> = {
  upload_game_body_package: "上传游戏本体",
  download_game_body_package: "下载游戏本体",
  install_cloud_game: "安装云端游戏",
  delete_remote_body_package: "删除云端本体",
  repair_cloud_body_manifest: "修复云端清单",
  update_game_body: "更新游戏本体",
  retry_game_body_update: "恢复游戏更新与清理",
  package_game_body: "打包游戏本体",
  uninstall_game_body: "卸载游戏本体",
  delete_game_body_package: "删除本地本体包",
  remove_game_from_library: "从库中移除游戏",
  retry_game_removal: "继续卸载或删除清理",
  sync_cloud_save: "云存档同步",
  restore_cloud_save: "恢复云端存档",
  restore_save_version: "恢复存档版本",
  launch_game: "启动游戏",
};

/** 类型 → 图标；同样以分类兜底，新增类型只会退化成同类图标，不会变成空白。 */
const TASK_ICONS: Record<string, Component> = {
  upload_game_body_package: CloudUpload,
  download_game_body_package: CloudDownload,
  restore_cloud_save: CloudDownload,
  install_cloud_game: CloudDownload,
  delete_remote_body_package: Trash2,
  delete_game_body_package: Trash2,
  uninstall_game_body: Trash2,
  remove_game_from_library: Trash2,
  retry_game_removal: Trash2,
  repair_cloud_body_manifest: RefreshCw,
  update_game_body: RefreshCw,
  retry_game_body_update: RefreshCw,
  package_game_body: CloudUpload,
};

const CATEGORY_ICONS: Record<TaskCategory, Component> = {
  body_transfer: CloudUpload,
  cloud_save_sync: RefreshCw,
  save_restore: History,
  session: Play,
  maintenance: RefreshCw,
};

function taskTitle(task: AppTask): string {
  return TASK_TITLES[task.taskType] ?? taskPolicyOf(task).label;
}

function taskIcon(task: AppTask): Component {
  return TASK_ICONS[task.taskType] ?? CATEGORY_ICONS[taskCategoryOf(task)];
}

function gameName(gameUid?: string): string {
  return props.games.find((game) => game.gameUid === gameUid)?.displayName
    || props.cloudGames.find((game) => game.gameUid === gameUid)?.displayName
    || "未知游戏";
}

function localGameForTask(task: AppTask): Game | undefined {
  if (task.gameUid) {
    const byUid = props.games.find((game) => game.gameUid === task.gameUid);
    if (byUid) return byUid;
  }
  const key = task.retry?.gameKey;
  if (key) {
    return props.games.find((game) => game.gameKey === key);
  }
  return undefined;
}

function storeKeywordForTask(task: AppTask): string {
  if (task.retry?.gameKey) return task.retry.gameKey;
  if (task.gameUid) {
    const cloud = props.cloudGames.find((game) => game.gameUid === task.gameUid);
    if (cloud) return cloud.gameKey || cloud.displayName;
  }
  return "";
}

function taskGameTarget(task: AppTask): { kind: "local"; gameUid: string } | { kind: "store"; keyword: string } | null {
  const local = localGameForTask(task);
  if (local) return { kind: "local", gameUid: local.gameUid };
  const keyword = storeKeywordForTask(task);
  if (keyword) return { kind: "store", keyword };
  return null;
}

function navigateToTaskGame(task: AppTask) {
  const target = taskGameTarget(task);
  if (!target) return;
  if (target.kind === "local") {
    emit("openGame", target.gameUid);
  } else {
    emit("openStoreGame", target.keyword);
  }
}

function retryIcon(task: AppTask) {
  const operation = task.retry?.operation;
  if (operation === "retry_game_body_update") return RefreshCw;
  return operation === "upload_game_body_package" || operation === "sync_cloud_save" ? CloudUpload : CloudDownload;
}

function statusLabel(status: AppTask["status"]): string {
  return { pending: "等待中", running: "进行中", success: "已完成", failed: "失败", cancelled: "已取消", interrupted: "异常中断" }[status];
}

function formatError(task: AppTask): string {
  return task.error || task.message;
}

function createdTimestamp(task: AppTask): number {
  const timestamp = Number(task.createdAt);
  if (Number.isFinite(timestamp)) return timestamp;
  const parsed = Date.parse(task.createdAt || "");
  return Number.isFinite(parsed) ? parsed : 0;
}

function compareCreatedAt(left: AppTask, right: AppTask): number {
  return createdTimestamp(left) - createdTimestamp(right) || left.taskId.localeCompare(right.taskId);
}

function statusRank(task: AppTask): number {
  return { running: 0, pending: 1, failed: 2, interrupted: 3, cancelled: 4, success: 5 }[task.status];
}

function formatTaskTime(value?: string): string {
  if (!value) return "";
  const timestamp = Number(value);
  if (!Number.isFinite(timestamp)) return value;
  return new Date(timestamp).toLocaleString("zh-CN", { year: "numeric", month: "2-digit", day: "2-digit", hour: "2-digit", minute: "2-digit" });
}

// 无需在挂载时主动刷新：任务流在首个订阅者（App.vue）出现时已完成首次拉取，
// 之后的每次变化都由后端推送驱动。
onUnmounted(() => {
  taskFeed.release();
});
</script>

<template>
  <section class="downloads-page page-enter">
    <header class="downloads-hero">
      <div class="downloads-hero-copy">
        <p class="eyebrow">下载与后台任务</p>
        <h1>下载与传输</h1>
        <p>实时追踪游戏本体下载、上传、云存档同步与游戏会话，离开页面后也会在底部状态栏持续显示。</p>
      </div>
      <div class="downloads-hero-right">
        <div class="downloads-metrics">
          <button class="downloads-metric is-active" type="button" title="筛选进行中任务" @click="statusFilter = activeCount > 0 ? 'active' : 'all'">
            <strong>{{ activeCount }}</strong>
            <span>进行中</span>
          </button>
          <button class="downloads-metric" :class="{ 'is-alert': failedCount > 0 }" type="button" title="筛选需关注任务" @click="focusAttentionTasks">
            <strong>{{ failedCount }}</strong>
            <span>需关注</span>
          </button>
          <button class="downloads-metric is-done" type="button" title="筛选已完成任务" @click="statusFilter = successCount > 0 ? 'success' : 'all'">
            <strong>{{ successCount }}</strong>
            <span>已完成</span>
          </button>
        </div>
        <button class="icon-button" type="button" title="刷新任务列表" aria-label="刷新任务列表" :disabled="loading || !!deleting" @click="refresh">
          <RefreshCw :size="17" :class="{ spin: loading }" />
        </button>
      </div>
    </header>

    <div v-if="loading" class="state-panel transfer-state"><span class="loader"></span><strong>正在读取传输任务</strong></div>
    <div v-else-if="error && !transferTasks.length" class="state-panel error-state"><XCircle :size="25" /><strong>传输任务读取失败</strong><p>{{ error }}</p><button type="button" @click="refresh">重试</button></div>
    <template v-else>
      <p v-if="actionNotice" class="notice-message transfer-batch-notice" role="status">{{ actionNotice }}</p>
      <p v-if="error" class="error-message" role="alert">{{ error }}</p>

      <div v-if="allTransferTasks.length" class="downloads-toolbar">
        <div class="downloads-filter-pills" role="tablist" aria-label="任务状态筛选">
          <button
            v-for="opt in filterOptions"
            :key="opt.key"
            class="filter-pill-btn"
            :class="{ active: statusFilter === opt.key }"
            type="button"
            role="tab"
            :aria-selected="statusFilter === opt.key"
            @click="statusFilter = opt.key"
          >
            <span>{{ opt.label }}</span>
            <span v-if="opt.count > 0 || opt.key === 'all'" class="filter-pill-count">{{ opt.count }}</span>
          </button>
        </div>

        <div class="downloads-toolbar-right">
          <label class="downloads-search-input">
            <Search :size="14" />
            <input v-model="searchQuery" type="search" placeholder="筛选任务..." aria-label="筛选传输任务" />
          </label>
          <select v-model="sortMode" class="sort-select" aria-label="任务排序方式">
            <option value="newest">最新创建</option>
            <option value="oldest">最早创建</option>
            <option value="status">按状态</option>
            <option value="game">按游戏</option>
          </select>
          <button
            v-if="retryableFailedTasks.length > 0"
            class="secondary-button compact-button downloads-retry-all-btn"
            type="button"
            :disabled="Boolean(retrying)"
            title="批量重试所有可重试的失败/中断任务"
            @click="retryAllFailed"
          >
            <LoaderCircle v-if="retrying === 'all'" :size="14" class="spin" />
            <RotateCcw v-else :size="14" />
            <span>重试全部失败 ({{ retryableFailedTasks.length }})</span>
          </button>
          <button class="secondary-button compact-button" type="button" :disabled="!finishedTransferTasks.length || deleting === 'all'" title="删除全部已结束的传输记录" @click="clearFinished">
            <LoaderCircle v-if="deleting === 'all'" :size="14" class="spin" />
            <Trash2 v-else :size="14" />清理已结束
          </button>
        </div>
      </div>

      <div v-if="!transferTasks.length" class="state-panel empty-state transfer-state">
        <div class="empty-icon"><CloudUpload :size="28" /></div>
        <strong>{{ allTransferTasks.length ? "没有符合条件的任务" : "还没有下载或传输任务" }}</strong>
        <p>{{ allTransferTasks.length ? "可以切换上方状态筛选或清空搜索词查看其他任务。" : "从游戏商店下载游戏、上传本体包或退出游戏自动同步存档时，任务会实时显示在这里。" }}</p>
      </div>

      <template v-else>
        <section v-if="activeDisplayTasks.length" class="downloads-section">
          <h2 class="downloads-section-title">正在进行 <span>{{ activeDisplayTasks.length }}</span></h2>
          <article v-for="task in activeDisplayTasks" :key="task.taskId" class="download-card" :class="`transfer-${task.status}`">
            <div class="transfer-icon"><component :is="taskIcon(task)" :size="20" /></div>
            <div class="transfer-copy">
              <div class="transfer-title"><strong>{{ taskTitle(task) }}</strong><span>{{ statusLabel(task.status) }}</span></div>
              <p>
                <button
                  v-if="taskGameTarget(task)"
                  class="transfer-game-link"
                  type="button"
                  :title="taskGameTarget(task)?.kind === 'local' ? '前往游戏详情' : '在游戏商店中查看'"
                  @click="navigateToTaskGame(task)"
                >
                  <span>{{ gameName(task.gameUid) }}</span>
                  <ArrowUpRight :size="13" />
                </button>
                <span v-else>{{ gameName(task.gameUid) }}</span>
              </p>
              <small>{{ task.message }} · {{ formatTaskTime(task.createdAt) }}</small>
            </div>
            <div class="transfer-progress">
              <strong class="download-card-progress-big">{{ isSessionTask(task) ? "运行中" : `${task.progress}%` }}</strong>
              <div v-if="!isSessionTask(task)" class="progress-track"><span :style="{ width: `${task.progress}%` }"></span></div>
            </div>
            <div class="transfer-card-actions">
              <button v-if="taskPolicyOf(task).cancellable" class="secondary-button compact-button" type="button" :disabled="cancelling === task.taskId" @click="cancel(task)">
                <LoaderCircle v-if="cancelling === task.taskId" :size="15" class="spin" />
                <XCircle v-else :size="15" />取消
              </button>
              <span v-else class="transfer-locked" title="该任务在完成前无法安全取消：中途放弃会留下不一致的状态">不可取消</span>
            </div>
          </article>
        </section>

        <section v-if="historyDisplayTasks.length" class="downloads-section">
          <h2 v-if="activeDisplayTasks.length || statusFilter === 'all'" class="downloads-section-title">
            历史记录 <span>{{ historyDisplayTasks.length }}</span>
          </h2>
          <article v-for="task in historyDisplayTasks" :key="task.taskId" class="download-card" :class="`transfer-${task.status}`">
            <div class="transfer-icon"><component :is="taskIcon(task)" :size="20" /></div>
            <div class="transfer-copy">
              <div class="transfer-title"><strong>{{ taskTitle(task) }}</strong><span>{{ statusLabel(task.status) }}</span></div>
              <p>
                <button
                  v-if="taskGameTarget(task)"
                  class="transfer-game-link"
                  type="button"
                  :title="taskGameTarget(task)?.kind === 'local' ? '前往游戏详情' : '在游戏商店中查看'"
                  @click="navigateToTaskGame(task)"
                >
                  <span>{{ gameName(task.gameUid) }}</span>
                  <ArrowUpRight :size="13" />
                </button>
                <span v-else>{{ gameName(task.gameUid) }}</span>
              </p>
              <small>{{ task.message }} · {{ formatTaskTime(task.createdAt) }}</small>
              <p v-if="task.status === 'failed' || task.status === 'interrupted'" class="transfer-error">{{ formatError(task) }}</p>
            </div>
            <div class="transfer-progress">
              <strong>{{ isSessionTask(task) ? "已结束" : `${task.progress}%` }}</strong>
              <div v-if="!isSessionTask(task)" class="progress-track"><span :style="{ width: `${task.progress}%` }"></span></div>
            </div>
            <div class="transfer-card-actions">
              <button v-if="(task.status === 'failed' || task.status === 'cancelled' || task.status === 'interrupted') && task.retry" class="secondary-button compact-button" type="button" :disabled="!!retrying" @click="retry(task)">
                <LoaderCircle v-if="retrying === task.taskId" :size="15" class="spin" />
                <component :is="retryIcon(task)" v-else :size="15" />重试
              </button>
              <CheckCircle2 v-if="task.status === 'success'" class="transfer-success-icon" :size="20" />
              <button class="icon-button danger-button" type="button" :disabled="deleting === task.taskId || deleting === 'all'" title="删除任务记录" aria-label="删除任务记录" @click="removeTask(task)">
                <LoaderCircle v-if="deleting === task.taskId" :size="15" class="spin" />
                <Trash2 v-else :size="15" />
              </button>
            </div>
          </article>
        </section>
      </template>
    </template>
  </section>
</template>
