<script setup lang="ts">
import {
  AlertCircle,
  CheckCircle2,
  HardDrive,
  Loader2,
  PauseCircle,
  RotateCw,
  Square,
  Trash2,
} from "lucide-vue-next";
import { computed } from "vue";
import type { TaskProgressItem } from "../stores/notifications";
import { formatBytes, formatEtaSeconds, formatSpeed } from "../utils/format";

const props = defineProps<{
  task: TaskProgressItem;
  testId?: string;
  busy?: boolean;
  cancelling?: boolean;
}>();

const emit = defineEmits<{
  cancel: [transferId: string];
  retry: [transferId: string];
  discard: [transferId: string];
}>();

interface StepDef {
  key: string;
  label: string;
  order: number;
}

const UPLOAD_STEPS: StepDef[] = [
  { key: "packaging", label: "打包", order: 1 },
  { key: "hashing", label: "校验", order: 2 },
  { key: "uploading", label: "上传", order: 3 },
  { key: "cleaning", label: "清理", order: 4 },
];

const INSTALL_STEPS: StepDef[] = [
  { key: "downloading", label: "下载", order: 1 },
  { key: "verifying", label: "校验", order: 2 },
  { key: "extracting", label: "解压", order: 3 },
  { key: "committing", label: "安装", order: 4 },
  { key: "cleaning", label: "清理", order: 5 },
];

const steps = computed(() => {
  if (props.task.kind === "body_upload") return UPLOAD_STEPS;
  if (props.task.kind === "body_install") return INSTALL_STEPS;
  return [];
});

const currentOrder = computed(() => {
  const p = props.task.phase;
  if (props.task.status === "done" || p === "done") return 99;
  if (props.task.kind === "body_upload") {
    if (p === "queued" || p === "scanning" || p === "packaging") return 1;
    if (p === "hashing") return 2;
    if (p === "uploading" || p === "finalizing") return 3;
    if (p === "cleaning") return 4;
  } else if (props.task.kind === "body_install") {
    if (p === "queued" || p === "downloading") return 1;
    if (p === "verifying") return 2;
    if (p === "extracting") return 3;
    if (p === "committing" || p === "finalizing") return 4;
    if (p === "cleaning") return 5;
  }
  return 0;
});

const showDiscard = computed(
  () =>
    props.task.canDiscard &&
    props.task.status !== "running" &&
    (props.task.stagingBytes > 0 || props.task.status !== "done"),
);

const speedLabel = computed(() =>
  props.task.status === "running" && props.task.speedBytesPerSec > 0
    ? formatSpeed(props.task.speedBytesPerSec)
    : "",
);

const etaLabel = computed(() => {
  if (props.task.status !== "running" || props.task.speedBytesPerSec <= 0) return "";
  const remaining = props.task.totalBytes - props.task.doneBytes;
  if (remaining <= 0) return "";
  return formatEtaSeconds(remaining / props.task.speedBytesPerSec);
});
</script>

<template>
  <div
    :data-testid="testId ?? 'transfer-progress-card'"
    class="rounded-lg border border-slate-700/80 bg-canvas/90 p-3 text-xs"
  >
    <div class="flex items-center justify-between gap-2">
      <div class="flex min-w-0 items-center gap-1.5 font-medium text-slate-200">
        <Loader2 v-if="task.status === 'running'" :size="13" class="shrink-0 animate-spin text-live" />
        <CheckCircle2 v-else-if="task.status === 'done'" :size="13" class="shrink-0 text-guard" />
        <PauseCircle
          v-else-if="task.status === 'cancelled' || task.status === 'interrupted'"
          :size="13"
          class="shrink-0 text-warn"
        />
        <AlertCircle v-else :size="13" class="shrink-0 text-danger" />
        <span class="truncate">{{ task.stage }}</span>
      </div>
      <span class="shrink-0 font-mono text-[11px] font-semibold tabular-nums text-white">
        总进度 {{ task.percent }}%
      </span>
    </div>

    <!-- 阶段步进条（本体上传 / 下载安装全生命周期可见） -->
    <div v-if="steps.length" class="mt-2 flex items-center gap-1 text-[10px]">
      <template v-for="(s, idx) in steps" :key="s.key">
        <span
          :class="[
            'rounded px-1.5 py-0.5 font-medium',
            currentOrder > s.order
              ? 'bg-guard/15 text-guard'
              : currentOrder === s.order
                ? task.status === 'error'
                  ? 'bg-danger/20 text-rose-300'
                  : task.status === 'cancelled' || task.status === 'interrupted'
                    ? 'bg-warn/20 text-amber-200'
                    : 'bg-live/20 text-sky-200'
                : 'bg-slate-800/80 text-slate-500',
          ]"
        >
          {{ currentOrder > s.order ? `${s.label} ✓` : s.label }}
        </span>
        <span v-if="idx < steps.length - 1" class="text-slate-600">→</span>
      </template>
    </div>

    <div
      role="progressbar"
      :aria-valuenow="task.percent"
      aria-valuemin="0"
      aria-valuemax="100"
      class="mt-2 h-1.5 w-full overflow-hidden rounded-full bg-slate-800"
    >
      <div
        :class="[
          'h-full rounded-full transition-all duration-200',
          task.status === 'error'
            ? 'bg-danger'
            : task.status === 'cancelled' || task.status === 'interrupted'
              ? 'bg-warn'
              : task.status === 'done'
                ? 'bg-guard'
                : 'bg-gradient-to-r from-brand to-live',
        ]"
        :style="{ width: `${task.percent}%` }"
      />
    </div>

    <div
      v-if="
        task.totalBytes > 0 ||
        task.totalFiles > 0 ||
        task.stagingBytes > 0 ||
        task.totalParts > 1 ||
        speedLabel
      "
      class="mt-1.5 flex flex-wrap items-center justify-between gap-2 font-mono text-[10px] text-slate-400"
    >
      <div class="flex flex-wrap items-center gap-2">
        <span v-if="task.totalBytes > 0">
          {{ formatBytes(task.doneBytes) }} / {{ formatBytes(task.totalBytes) }}
        </span>
        <span v-if="speedLabel" data-testid="task-speed-label" class="font-semibold text-live">
          {{ speedLabel }}
        </span>
        <span v-if="etaLabel" data-testid="task-eta-label" class="text-slate-300">
          {{ etaLabel }}
        </span>
        <span v-if="task.totalFiles > 0">
          {{ task.doneFiles }} / {{ task.totalFiles }} 文件
        </span>
        <span v-if="task.totalParts > 1" class="text-sky-300">
          分片 {{ task.uploadedParts }}/{{ task.totalParts }}
        </span>
      </div>
      <span
        v-if="task.stagingBytes > 0"
        class="inline-flex items-center gap-1 rounded bg-slate-800 px-1.5 py-0.5 text-[10px] text-amber-300"
      >
        <HardDrive :size="10" />
        暂存 {{ formatBytes(task.stagingBytes) }}{{ task.archiveReady ? " · 可续传" : "" }}
      </span>
    </div>

    <!-- 运行中取消 / 失败与中断续传重试 / 暂存清理按钮 -->
    <div
      v-if="task.canCancel || task.canRetry || showDiscard"
      class="mt-2.5 flex flex-wrap items-center justify-end gap-1.5 border-t border-slate-800/80 pt-2"
    >
      <button
        v-if="task.canCancel"
        type="button"
        data-testid="task-cancel-btn"
        :disabled="Boolean(cancelling)"
        class="inline-flex items-center gap-1 rounded-md border border-rose-500/40 bg-rose-500/10 px-2 py-1 text-[11px] font-medium text-rose-200 hover:bg-rose-500/20 disabled:opacity-50 cursor-pointer"
        @click="emit('cancel', task.transferId)"
      >
        <Square :size="10" />
        取消任务
      </button>

      <button
        v-if="task.canRetry"
        type="button"
        data-testid="task-retry-btn"
        :disabled="busy"
        class="inline-flex items-center gap-1 rounded-md bg-brand px-2.5 py-1 text-[11px] font-semibold text-white hover:bg-blue-500 disabled:opacity-50 cursor-pointer"
        @click="emit('retry', task.transferId)"
      >
        <RotateCw :size="11" :class="{ 'animate-spin': busy }" />
        {{ task.archiveReady ? "跳过前置直接续传" : "重试任务" }}
      </button>

      <button
        v-if="showDiscard"
        type="button"
        data-testid="task-discard-btn"
        :disabled="busy"
        class="inline-flex items-center gap-1 rounded-md border border-slate-700 bg-elevated px-2 py-1 text-[11px] text-slate-300 hover:border-rose-500/40 hover:text-rose-200 disabled:opacity-50 cursor-pointer"
        @click="emit('discard', task.transferId)"
      >
        <Trash2 :size="11" />
        {{ task.stagingBytes > 0 ? `清理暂存 (${formatBytes(task.stagingBytes)})` : "移除记录" }}
      </button>
    </div>
  </div>
</template>
