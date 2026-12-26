import { defineStore } from "pinia";
import { computed, ref } from "vue";
import {
  bodyExtCancelTransfer,
  bodyExtDiscardTransfer,
  bodyExtListTransfers,
  bodyExtRetryTransfer,
} from "../api/commands";
import type { AppEventPayloads } from "../api/events";
import type { BodyTransferRecordView, DiscardTransferResult } from "../api/types";
import type { ToastItem } from "./toast";

export type TaskKind = "save_sync" | "body_upload" | "body_install";
export type TaskStatus = "running" | "done" | "error" | "cancelled" | "interrupted";

export interface TaskProgressItem {
  transferId: string;
  gameId: string;
  gameName: string;
  remoteId?: string;
  kind: TaskKind;
  direction: "push" | "pull";
  phase: string;
  stage: string;
  doneBytes: number;
  totalBytes: number;
  speedBytesPerSec: number;
  doneFiles: number;
  totalFiles: number;
  percent: number;
  status: TaskStatus;
  versionId?: string | null;
  archiveReady: boolean;
  stagingBytes: number;
  uploadedParts: number;
  totalParts: number;
  errorMessage?: string | null;
  canCancel: boolean;
  canRetry: boolean;
  canDiscard: boolean;
  startedAt: number;
  updatedAt: number;
}

export interface NotificationEntry {
  id: string;
  message: string;
  tone: ToastItem["tone"];
  createdAt: number;
  read: boolean;
  gameId?: string;
}

const MAX_TASKS = 30;
const MAX_HISTORY = 80;

function isRecoverableStatus(status: TaskStatus): boolean {
  return status === "error" || status === "cancelled" || status === "interrupted";
}

function isResumableBodyTask(task: Pick<TaskProgressItem, "kind">): boolean {
  return task.kind === "body_upload" || task.kind === "body_install";
}

function isRecoverableTask(
  task: Pick<TaskProgressItem, "kind" | "status" | "stagingBytes">,
): boolean {
  return task.stagingBytes > 0 || (isResumableBodyTask(task) && isRecoverableStatus(task.status));
}

export function isClearableTask(
  task: Pick<TaskProgressItem, "kind" | "status" | "stagingBytes">,
): boolean {
  return task.status !== "running" && !isRecoverableTask(task);
}

function taskSortBucket(task: Pick<TaskProgressItem, "kind" | "status" | "stagingBytes">): number {
  if (task.status === "running") return 0;
  if (isRecoverableTask(task)) return 1;
  return 2;
}

function compareTasksStable(a: TaskProgressItem, b: TaskProgressItem): number {
  const bucketDiff = taskSortBucket(a) - taskSortBucket(b);
  if (bucketDiff !== 0) return bucketDiff;
  // 进行中任务严格按启动时间升序（先进先固定），彻底避免并发进度刷新导致卡片和顶栏进度条来回跳动
  if (a.status === "running") {
    const startDiff = a.startedAt - b.startedAt;
    if (startDiff !== 0) return startDiff;
    return a.transferId.localeCompare(b.transferId);
  }
  const updDiff = b.updatedAt - a.updatedAt;
  if (updDiff !== 0) return updDiff;
  return a.transferId.localeCompare(b.transferId);
}

function sortAndCapTasks(list: TaskProgressItem[]): TaskProgressItem[] {
  const sorted = [...list].sort(compareTasksStable);
  if (sorted.length <= MAX_TASKS) return sorted;
  const pinned = sorted.filter((t) => t.status === "running" || isRecoverableTask(t));
  const rest = sorted.filter((t) => !(t.status === "running" || isRecoverableTask(t)));
  const keepRest = Math.max(0, MAX_TASKS - pinned.length);
  return [...pinned, ...rest.slice(0, keepRest)].sort(compareTasksStable);
}

function viewToTaskItem(v: BodyTransferRecordView): TaskProgressItem {
  return {
    transferId: v.transferId,
    gameId: v.gameId,
    gameName: v.gameName,
    remoteId: v.remoteId,
    kind: v.kind,
    direction: v.direction,
    phase: v.phase,
    stage: v.stage,
    doneBytes: v.doneBytes,
    totalBytes: v.totalBytes,
    speedBytesPerSec: v.speedBytesPerSec ?? 0,
    doneFiles: v.doneFiles,
    totalFiles: v.totalFiles,
    percent: v.percent,
    status: v.status,
    versionId: v.versionId,
    archiveReady: v.archiveReady,
    stagingBytes: v.stagingBytes,
    uploadedParts: v.uploadedParts,
    totalParts: v.totalParts,
    errorMessage: v.errorMessage,
    canCancel: v.canCancel,
    canRetry: v.canRetry,
    canDiscard: v.canDiscard,
    startedAt: v.createdAt * 1000,
    updatedAt: v.updatedAt * 1000,
  };
}

export const useNotificationsStore = defineStore("notifications", () => {
  const tasks = ref<TaskProgressItem[]>([]);
  const history = ref<NotificationEntry[]>([]);
  const panelOpen = ref(false);
  const busyTransferIds = ref<Record<string, boolean>>({});
  const cancellingTransferIds = ref<Record<string, boolean>>({});

  const runningTasks = computed(() => tasks.value.filter((t) => t.status === "running"));
  const primaryRunningTask = computed(() => runningTasks.value[0] ?? null);
  const recoverableTasks = computed(() => tasks.value.filter((t) => isRecoverableTask(t)));
  const hasClearableTasks = computed(() => tasks.value.some((t) => isClearableTask(t)));
  const unreadCount = computed(() => history.value.filter((n) => !n.read).length);

  function activeTaskForGame(gameId: string, kind?: TaskKind): TaskProgressItem | null {
    return (
      tasks.value.find(
        (t) => t.status === "running" && t.gameId === gameId && (!kind || t.kind === kind),
      ) ?? null
    );
  }

  function latestVisibleTaskForGame(gameId: string, kind?: TaskKind): TaskProgressItem | null {
    const running = activeTaskForGame(gameId, kind);
    if (running) return running;
    return (
      tasks.value.find(
        (t) => t.gameId === gameId && (!kind || t.kind === kind) && isRecoverableTask(t),
      ) ?? null
    );
  }

  function activeTaskByKind(kind: TaskKind): TaskProgressItem | null {
    return tasks.value.find((t) => t.status === "running" && t.kind === kind) ?? null;
  }

  function latestVisibleTaskByKind(kind: TaskKind): TaskProgressItem | null {
    const running = activeTaskByKind(kind);
    if (running) return running;
    return tasks.value.find((t) => t.kind === kind && isRecoverableTask(t)) ?? null;
  }

  function upsertTask(next: TaskProgressItem) {
    const idx = tasks.value.findIndex((t) => t.transferId === next.transferId);
    if (idx >= 0) {
      const updated = [...tasks.value];
      updated[idx] = next;
      tasks.value = sortAndCapTasks(updated);
    } else {
      tasks.value = sortAndCapTasks([next, ...tasks.value]);
    }
  }

  function applyTransferProgress(payload: AppEventPayloads["sync://transfer-progress"]) {
    const now = Date.now();
    const prev = tasks.value.find((t) => t.transferId === payload.transferId) ?? null;
    const status: TaskStatus = payload.status ?? "running";
    const kind: TaskKind = payload.kind ?? prev?.kind ?? "save_sync";
    let percent = payload.percent;
    if (percent === undefined) {
      if (status === "done") {
        percent = 100;
      } else if (payload.totalBytes > 0) {
        percent = Math.min(99, Math.round((payload.doneBytes / payload.totalBytes) * 100));
      } else {
        percent = prev?.percent ?? 0;
      }
    }
    const clampedPercent = Math.max(0, Math.min(100, Math.round(percent)));
    const isBodyTask = kind === "body_upload" || kind === "body_install";
    upsertTask({
      transferId: payload.transferId,
      gameId: payload.gameId,
      gameName: payload.gameName?.trim() || prev?.gameName || payload.gameId,
      remoteId: payload.remoteId ?? prev?.remoteId,
      kind,
      direction: payload.direction,
      phase: payload.phase ?? prev?.phase ?? (status === "done" ? "done" : "running"),
      stage: payload.stage,
      doneBytes: payload.doneBytes,
      totalBytes: payload.totalBytes,
      speedBytesPerSec: status === "running" ? (payload.speedBytesPerSec ?? prev?.speedBytesPerSec ?? 0) : 0,
      doneFiles: payload.doneFiles ?? prev?.doneFiles ?? 0,
      totalFiles: payload.totalFiles ?? prev?.totalFiles ?? 0,
      percent: clampedPercent,
      status,
      versionId: payload.versionId ?? prev?.versionId,
      archiveReady: payload.archiveReady ?? prev?.archiveReady ?? false,
      stagingBytes: payload.stagingBytes ?? prev?.stagingBytes ?? 0,
      uploadedParts: payload.uploadedParts ?? prev?.uploadedParts ?? 0,
      totalParts: payload.totalParts ?? prev?.totalParts ?? 0,
      errorMessage: payload.errorMessage ?? (status === "error" ? prev?.errorMessage : null),
      canCancel: payload.canCancel ?? (isBodyTask && status === "running"),
      canRetry: payload.canRetry ?? (isBodyTask && isRecoverableStatus(status)),
      canDiscard: payload.canDiscard ?? (isBodyTask && status !== "running"),
      startedAt: prev?.startedAt ?? now,
      updatedAt: now,
    });
  }

  async function hydrateBodyTransfers() {
    const records = await bodyExtListTransfers();
    const merged = new Map<string, TaskProgressItem>();
    for (const existing of tasks.value) {
      merged.set(existing.transferId, existing);
    }
    for (const rec of records) {
      merged.set(rec.transferId, viewToTaskItem(rec));
    }
    tasks.value = sortAndCapTasks(Array.from(merged.values()));
  }

  async function cancelTransfer(transferId: string): Promise<BodyTransferRecordView> {
    cancellingTransferIds.value = { ...cancellingTransferIds.value, [transferId]: true };
    try {
      const updated = await bodyExtCancelTransfer(transferId);
      upsertTask(viewToTaskItem(updated));
      return updated;
    } finally {
      const next = { ...cancellingTransferIds.value };
      delete next[transferId];
      cancellingTransferIds.value = next;
    }
  }

  async function retryTransfer(transferId: string): Promise<BodyTransferRecordView> {
    busyTransferIds.value = { ...busyTransferIds.value, [transferId]: true };
    try {
      const updated = await bodyExtRetryTransfer(transferId);
      upsertTask(viewToTaskItem(updated));
      return updated;
    } finally {
      const next = { ...busyTransferIds.value };
      delete next[transferId];
      busyTransferIds.value = next;
    }
  }

  async function discardTransfer(transferId: string): Promise<DiscardTransferResult> {
    busyTransferIds.value = { ...busyTransferIds.value, [transferId]: true };
    try {
      const res = await bodyExtDiscardTransfer(transferId);
      tasks.value = tasks.value.filter((t) => t.transferId !== transferId);
      return res;
    } finally {
      const next = { ...busyTransferIds.value };
      delete next[transferId];
      busyTransferIds.value = next;
    }
  }

  function markGameTasksCompleted(
    gameId: string,
    kind: TaskKind = "save_sync",
    stage = "云端同步已完成",
  ) {
    const now = Date.now();
    tasks.value = tasks.value.map((t) =>
      t.gameId === gameId && t.kind === kind && t.status === "running"
        ? {
            ...t,
            status: "done",
            phase: "done",
            percent: 100,
            stage,
            canCancel: false,
            canRetry: false,
            updatedAt: now,
          }
        : t,
    );
  }

  function recordNotification(
    message: string,
    tone: ToastItem["tone"] = "info",
    gameId?: string,
  ) {
    const id = `${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;
    const entry: NotificationEntry = {
      id,
      message,
      tone,
      createdAt: Date.now(),
      read: false,
      gameId,
    };
    history.value = [entry, ...history.value].slice(0, MAX_HISTORY);
  }

  function togglePanel() {
    panelOpen.value = !panelOpen.value;
  }

  function setPanelOpen(open: boolean) {
    panelOpen.value = open;
  }

  function markAllRead() {
    history.value = history.value.map((n) => (n.read ? n : { ...n, read: true }));
  }

  function clearHistory() {
    history.value = [];
  }

  async function dismissFinishedTask(transferId: string): Promise<void> {
    const target = tasks.value.find((t) => t.transferId === transferId);
    if (!target || !isClearableTask(target)) return;
    tasks.value = tasks.value.filter((t) => t.transferId !== transferId);
    if (isResumableBodyTask(target)) {
      try {
        await bodyExtDiscardTransfer(transferId);
      } catch {
        // 磁盘元数据可能已不存在，忽略清理残余错误
      }
    }
  }

  async function clearFinishedTasks(): Promise<void> {
    const toRemove = tasks.value.filter((t) => isClearableTask(t));
    if (!toRemove.length) return;
    tasks.value = tasks.value.filter((t) => !isClearableTask(t));
    const persistedBodyIds = toRemove
      .filter((t) => isResumableBodyTask(t))
      .map((t) => t.transferId);
    if (persistedBodyIds.length > 0) {
      await Promise.allSettled(persistedBodyIds.map((id) => bodyExtDiscardTransfer(id)));
    }
  }

  async function clearAllClearable(): Promise<void> {
    clearHistory();
    await clearFinishedTasks();
  }

  return {
    tasks,
    history,
    panelOpen,
    busyTransferIds,
    cancellingTransferIds,
    runningTasks,
    primaryRunningTask,
    recoverableTasks,
    hasClearableTasks,
    unreadCount,
    isClearableTask,
    activeTaskForGame,
    latestVisibleTaskForGame,
    activeTaskByKind,
    latestVisibleTaskByKind,
    applyTransferProgress,
    hydrateBodyTransfers,
    cancelTransfer,
    retryTransfer,
    discardTransfer,
    dismissFinishedTask,
    markGameTasksCompleted,
    recordNotification,
    togglePanel,
    setPanelOpen,
    markAllRead,
    clearHistory,
    clearFinishedTasks,
    clearAllClearable,
  };
});
