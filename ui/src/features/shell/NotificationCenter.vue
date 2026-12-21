<script setup lang="ts">
import {
  AlertTriangle,
  Bell,
  CheckCheck,
  CheckCircle2,
  CloudUpload,
  Download,
  Info,
  Loader2,
  RefreshCw,
  Trash2,
  X,
  XCircle,
} from "lucide-vue-next";
import { computed, onMounted, onUnmounted, ref } from "vue";
import TransferProgressCard from "../../components/TransferProgressCard.vue";
import { useNotificationsStore, type TaskKind } from "../../stores/notifications";

const notifications = useNotificationsStore();
const rootRef = ref<HTMLElement | null>(null);

const hasFinishedTasks = computed(() =>
  notifications.tasks.some((t) => t.status !== "running"),
);

function taskKindLabel(kind: TaskKind): string {
  if (kind === "body_upload") return "本体上传";
  if (kind === "body_install") return "本体安装";
  return "存档同步";
}

function runningPillLabel(kind: TaskKind): string {
  if (kind === "body_upload") return "上传中";
  if (kind === "body_install") return "安装中";
  return "同步中";
}

function formatClock(ms: number): string {
  const d = new Date(ms);
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`;
}

function handleDocumentClick(ev: MouseEvent) {
  if (!notifications.panelOpen) return;
  const target = ev.target as Node | null;
  if (rootRef.value && target && !rootRef.value.contains(target)) {
    notifications.setPanelOpen(false);
  }
}

onMounted(() => {
  document.addEventListener("mousedown", handleDocumentClick);
});

onUnmounted(() => {
  document.removeEventListener("mousedown", handleDocumentClick);
});
</script>

<template>
  <div ref="rootRef" class="relative">
    <button
      type="button"
      data-testid="notification-center-btn"
      :aria-expanded="notifications.panelOpen"
      aria-label="通知与任务中心"
      :class="[
        'relative flex items-center gap-1.5 rounded-md border px-2.5 py-1.5 text-xs font-medium transition cursor-pointer',
        notifications.primaryRunningTask
          ? 'border-live/50 bg-live/15 text-sky-100 hover:bg-live/20'
          : notifications.panelOpen
            ? 'border-slate-600 bg-elevated text-white'
            : 'border-slate-800 bg-surface text-slate-300 hover:border-slate-700 hover:text-white',
      ]"
      @click="notifications.togglePanel()"
    >
      <template v-if="notifications.primaryRunningTask">
        <Loader2 :size="14" class="animate-spin text-live" />
        <span class="tabular-nums">
          {{ runningPillLabel(notifications.primaryRunningTask.kind) }}
          {{ notifications.primaryRunningTask.percent }}%
        </span>
        <span
          v-if="notifications.runningTasks.length > 1"
          class="rounded bg-live/25 px-1 text-[10px] text-sky-200"
        >
          +{{ notifications.runningTasks.length - 1 }}
        </span>
      </template>
      <template v-else>
        <Bell :size="14" />
        <span class="hidden sm:inline">通知</span>
      </template>

      <span
        v-if="notifications.unreadCount > 0"
        data-testid="notification-unread-badge"
        class="inline-flex min-w-4 items-center justify-center rounded-full bg-brand px-1 text-[10px] font-bold leading-4 text-white"
      >
        {{ notifications.unreadCount > 99 ? "99+" : notifications.unreadCount }}
      </span>
    </button>

    <div
      v-if="notifications.panelOpen"
      data-testid="notification-center-panel"
      class="absolute right-0 top-full z-50 mt-2 flex max-h-[78vh] w-96 flex-col overflow-hidden rounded-xl border border-slate-700/90 bg-surface shadow-2xl shadow-black/60"
    >
      <div class="flex items-center justify-between border-b border-slate-800 px-4 py-3">
        <div class="flex items-center gap-2">
          <Bell :size="14" class="text-live" />
          <h3 class="text-xs font-semibold text-white">通知与任务中心</h3>
          <span
            v-if="notifications.runningTasks.length > 0"
            class="rounded-full bg-live/15 px-2 py-0.5 text-[10px] font-semibold text-live"
          >
            {{ notifications.runningTasks.length }} 进行中
          </span>
        </div>
        <button
          type="button"
          class="rounded p-1 text-slate-400 hover:bg-elevated hover:text-white cursor-pointer"
          aria-label="关闭通知中心"
          @click="notifications.setPanelOpen(false)"
        >
          <X :size="14" />
        </button>
      </div>

      <div class="flex-1 space-y-4 overflow-y-auto p-3.5 text-xs">
        <!-- 活跃与近期任务 -->
        <div data-testid="notif-task-list" class="space-y-2">
          <div class="flex items-center justify-between">
            <span class="text-[11px] font-semibold text-slate-400">后台传输与打包任务</span>
            <button
              v-if="hasFinishedTasks"
              type="button"
              data-testid="notif-clear-tasks"
              class="text-[11px] text-slate-400 hover:text-slate-200 cursor-pointer"
              @click="notifications.clearFinishedTasks()"
            >
              清理已完成
            </button>
          </div>

          <div
            v-if="!notifications.tasks.length"
            class="rounded-lg border border-dashed border-slate-800 bg-canvas/50 px-3 py-3 text-center text-[11px] text-slate-500"
          >
            当前没有传输或打包任务
          </div>

          <div v-for="task in notifications.tasks" :key="task.transferId" class="space-y-1">
            <div class="flex items-center justify-between gap-2 px-0.5 text-[11px]">
              <div class="flex min-w-0 items-center gap-1.5">
                <CloudUpload v-if="task.kind === 'body_upload'" :size="12" class="shrink-0 text-live" />
                <Download v-else-if="task.kind === 'body_install'" :size="12" class="shrink-0 text-guard" />
                <RefreshCw v-else :size="12" class="shrink-0 text-brand" />
                <span class="rounded bg-elevated px-1.5 py-0.5 text-[10px] text-slate-300">
                  {{ taskKindLabel(task.kind) }}
                </span>
                <span class="truncate font-medium text-white">{{ task.gameName }}</span>
              </div>
              <span class="shrink-0 font-mono text-[10px] text-slate-500">
                {{ formatClock(task.updatedAt) }}
              </span>
            </div>
            <TransferProgressCard :task="task" :test-id="`notif-task-${task.transferId}`" />
          </div>
        </div>

        <!-- 历史通知记录 -->
        <div data-testid="notif-history-list" class="space-y-2 border-t border-slate-800 pt-3">
          <div class="flex items-center justify-between">
            <span class="text-[11px] font-semibold text-slate-400">
              通知历史（{{ notifications.history.length }}）
            </span>
            <div class="flex items-center gap-2">
              <button
                v-if="notifications.unreadCount > 0"
                type="button"
                data-testid="notif-mark-all-read"
                class="inline-flex items-center gap-1 text-[11px] text-brand hover:text-blue-300 cursor-pointer"
                @click="notifications.markAllRead()"
              >
                <CheckCheck :size="12" />
                全部已读
              </button>
              <button
                v-if="notifications.history.length > 0"
                type="button"
                data-testid="notif-clear-history"
                class="inline-flex items-center gap-1 text-[11px] text-slate-400 hover:text-rose-300 cursor-pointer"
                @click="notifications.clearHistory()"
              >
                <Trash2 :size="11" />
                清空
              </button>
            </div>
          </div>

          <div
            v-if="!notifications.history.length"
            class="rounded-lg border border-dashed border-slate-800 bg-canvas/50 px-3 py-4 text-center text-[11px] text-slate-500"
          >
            暂无通知记录，后续同步、备份、上传与异常提醒都会沉淀于此。
          </div>

          <div v-else class="space-y-1.5">
            <div
              v-for="item in notifications.history"
              :key="item.id"
              :class="[
                'flex items-start gap-2 rounded-lg border px-2.5 py-2 text-[11px]',
                item.read
                  ? 'border-slate-800/70 bg-canvas/50 text-slate-400'
                  : 'border-slate-700/90 bg-elevated/70 text-slate-200',
              ]"
            >
              <CheckCircle2 v-if="item.tone === 'success'" :size="13" class="mt-0.5 shrink-0 text-guard" />
              <AlertTriangle v-else-if="item.tone === 'warn'" :size="13" class="mt-0.5 shrink-0 text-warn" />
              <XCircle v-else-if="item.tone === 'error'" :size="13" class="mt-0.5 shrink-0 text-danger" />
              <Info v-else :size="13" class="mt-0.5 shrink-0 text-live" />
              <div class="min-w-0 flex-1">
                <p class="break-words leading-relaxed">{{ item.message }}</p>
                <span class="mt-0.5 block font-mono text-[10px] text-slate-500">
                  {{ formatClock(item.createdAt) }}
                </span>
              </div>
              <span v-if="!item.read" class="mt-1.5 h-1.5 w-1.5 shrink-0 rounded-full bg-brand" />
            </div>
          </div>
        </div>
      </div>
    </div>
  </div>
</template>
