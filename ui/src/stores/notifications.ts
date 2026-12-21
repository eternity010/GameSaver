import { defineStore } from "pinia";
import { computed, ref } from "vue";
import type { AppEventPayloads } from "../api/events";
import type { ToastItem } from "./toast";

export type TaskKind = "save_sync" | "body_upload" | "body_install";
export type TaskStatus = "running" | "done" | "error";

export interface TaskProgressItem {
  transferId: string;
  gameId: string;
  gameName: string;
  kind: TaskKind;
  direction: "push" | "pull";
  stage: string;
  doneBytes: number;
  totalBytes: number;
  doneFiles: number;
  totalFiles: number;
  percent: number;
  status: TaskStatus;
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

export const useNotificationsStore = defineStore("notifications", () => {
  const tasks = ref<TaskProgressItem[]>([]);
  const history = ref<NotificationEntry[]>([]);
  const panelOpen = ref(false);

  const runningTasks = computed(() => tasks.value.filter((t) => t.status === "running"));
  const primaryRunningTask = computed(() => runningTasks.value[0] ?? null);
  const unreadCount = computed(() => history.value.filter((n) => !n.read).length);

  function activeTaskForGame(gameId: string, kind?: TaskKind): TaskProgressItem | null {
    return (
      tasks.value.find(
        (t) => t.status === "running" && t.gameId === gameId && (!kind || t.kind === kind),
      ) ?? null
    );
  }

  function activeTaskByKind(kind: TaskKind): TaskProgressItem | null {
    return tasks.value.find((t) => t.status === "running" && t.kind === kind) ?? null;
  }

  function applyTransferProgress(payload: AppEventPayloads["sync://transfer-progress"]) {
    const now = Date.now();
    const idx = tasks.value.findIndex((t) => t.transferId === payload.transferId);
    const prev = idx >= 0 ? tasks.value[idx] : null;
    const status: TaskStatus = payload.status ?? "running";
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
    const next: TaskProgressItem = {
      transferId: payload.transferId,
      gameId: payload.gameId,
      gameName: payload.gameName?.trim() || prev?.gameName || payload.gameId,
      kind: payload.kind ?? prev?.kind ?? "save_sync",
      direction: payload.direction,
      stage: payload.stage,
      doneBytes: payload.doneBytes,
      totalBytes: payload.totalBytes,
      doneFiles: payload.doneFiles ?? prev?.doneFiles ?? 0,
      totalFiles: payload.totalFiles ?? prev?.totalFiles ?? 0,
      percent: clampedPercent,
      status,
      startedAt: prev?.startedAt ?? now,
      updatedAt: now,
    };
    if (idx >= 0) {
      const updated = [...tasks.value];
      updated[idx] = next;
      tasks.value = updated;
    } else {
      tasks.value = [next, ...tasks.value].slice(0, MAX_TASKS);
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
        ? { ...t, status: "done", percent: 100, stage, updatedAt: now }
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

  function clearFinishedTasks() {
    tasks.value = tasks.value.filter((t) => t.status === "running");
  }

  return {
    tasks,
    history,
    panelOpen,
    runningTasks,
    primaryRunningTask,
    unreadCount,
    activeTaskForGame,
    activeTaskByKind,
    applyTransferProgress,
    markGameTasksCompleted,
    recordNotification,
    togglePanel,
    setPanelOpen,
    markAllRead,
    clearHistory,
    clearFinishedTasks,
  };
});
