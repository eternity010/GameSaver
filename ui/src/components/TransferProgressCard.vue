<script setup lang="ts">
import { AlertCircle, CheckCircle2, Loader2 } from "lucide-vue-next";
import type { TaskProgressItem } from "../stores/notifications";
import { formatBytes } from "../utils/format";

defineProps<{
  task: TaskProgressItem;
  testId?: string;
}>();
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
        <AlertCircle v-else :size="13" class="shrink-0 text-danger" />
        <span class="truncate">{{ task.stage }}</span>
      </div>
      <span class="shrink-0 font-mono text-[11px] font-semibold tabular-nums text-white">
        {{ task.percent }}%
      </span>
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
            : task.status === 'done'
              ? 'bg-guard'
              : 'bg-gradient-to-r from-brand to-live',
        ]"
        :style="{ width: `${task.percent}%` }"
      />
    </div>

    <div
      v-if="task.totalBytes > 0 || task.totalFiles > 0"
      class="mt-1.5 flex flex-wrap items-center justify-between gap-2 font-mono text-[11px] text-slate-400"
    >
      <span v-if="task.totalBytes > 0">
        {{ formatBytes(task.doneBytes) }} / {{ formatBytes(task.totalBytes) }}
      </span>
      <span v-if="task.totalFiles > 0">
        {{ task.doneFiles }} / {{ task.totalFiles }} 文件
      </span>
    </div>
  </div>
</template>
