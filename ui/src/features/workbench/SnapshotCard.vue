<script setup lang="ts">
import {
  CheckCircle2,
  FileDiff,
  FolderSearch,
  Laptop,
  Monitor,
  Pin,
  RotateCcw,
} from "lucide-vue-next";
import { computed } from "vue";
import type { SnapshotSummary } from "../../api/types";
import { formatBytes, formatUnixTime } from "../../utils/format";
import {
  formatSnapshotTitle,
  resolveDeviceOrigin,
  snapshotKindLabel,
} from "./snapshotFormat";

const props = defineProps<{
  snapshot: SnapshotSummary;
  isActiveHead: boolean;
  isBranchTip: boolean;
  syncedRemoteName?: string | null;
  localDeviceId?: string | null;
  localDeviceName?: string | null;
  knownDeviceNames: Record<string, string>;
}>();

const emit = defineEmits<{
  inspect: [snapshot: SnapshotSummary];
  diff: [snapshot: SnapshotSummary];
  restore: [snapshot: SnapshotSummary];
}>();

const origin = computed(() =>
  resolveDeviceOrigin(
    props.snapshot.device_id,
    props.localDeviceId,
    props.localDeviceName,
    props.knownDeviceNames,
  ),
);

const titleText = computed(() => formatSnapshotTitle(props.snapshot, origin.value));
</script>

<template>
  <div
    :data-testid="`snapshot-card-${snapshot.snapshot_id}`"
    :class="[
      'flex flex-wrap items-center justify-between gap-3 rounded-lg border px-4 py-3 text-xs transition-colors',
      isActiveHead
        ? 'border-brand/70 bg-brand/[0.06]'
        : 'border-slate-800 bg-canvas',
    ]"
  >
    <div class="min-w-0 flex-1 space-y-1">
      <div class="flex flex-wrap items-center gap-1.5">
        <span
          v-if="isActiveHead"
          :data-testid="`active-head-pill-${snapshot.snapshot_id}`"
          class="inline-flex items-center gap-1 rounded-full bg-brand/20 px-2 py-0.5 text-[10px] font-semibold text-blue-200 ring-1 ring-brand/40"
        >
          当前生效
        </span>
        <span
          v-if="isBranchTip && !isActiveHead"
          :data-testid="`branch-tip-pill-${snapshot.snapshot_id}`"
          class="inline-flex items-center gap-1 rounded-full bg-warn/15 px-2 py-0.5 text-[10px] font-semibold text-amber-200 ring-1 ring-warn/35"
        >
          分支最新
        </span>
        <span class="rounded bg-elevated px-2 py-0.5 text-[11px] font-medium text-blue-300">
          {{ snapshotKindLabel(snapshot.kind) }}
        </span>
        <span
          :data-testid="`device-origin-pill-${snapshot.snapshot_id}`"
          :title="`来源设备：${origin.fullName} (${snapshot.device_id})`"
          :class="[
            'inline-flex items-center gap-1 rounded-full px-2 py-0.5 text-[10px] font-medium',
            origin.isLocal
              ? 'border border-slate-700/80 bg-elevated/80 text-slate-300'
              : 'border border-violet-500/35 bg-violet-500/15 text-violet-200',
          ]"
        >
          <Monitor v-if="origin.isLocal" :size="10" />
          <Laptop v-else :size="10" />
          {{ origin.label }}
        </span>
        <span v-if="snapshot.pinned" class="inline-flex items-center gap-0.5 text-warn">
          <Pin :size="11" />
          已固定
        </span>
        <span
          v-if="syncedRemoteName"
          :data-testid="`cloud-synced-pill-${snapshot.snapshot_id}`"
          class="inline-flex items-center gap-1 rounded-full bg-guard/15 px-2 py-0.5 text-[10px] font-medium text-guard"
        >
          <CheckCircle2 :size="11" />
          云端最新 ({{ syncedRemoteName }})
        </span>
        <span class="truncate font-medium text-white" :title="titleText">
          {{ titleText }}
        </span>
        <span class="font-mono text-[11px] text-slate-500">
          #{{ snapshot.snapshot_id.slice(0, 8) }}
        </span>
      </div>

      <div class="flex flex-wrap items-center gap-3 text-[11px] text-slate-500">
        <span>{{ formatUnixTime(snapshot.created_at) }}</span>
        <button
          type="button"
          class="text-slate-400 underline-offset-2 hover:text-live hover:underline cursor-pointer"
          @click="emit('inspect', snapshot)"
        >
          {{ snapshot.file_count }} 文件 · {{ snapshot.registry_count }} 注册表项
        </button>
        <span>
          逻辑 {{ formatBytes(snapshot.logical_bytes) }} → CAS 实占
          <strong class="text-slate-300">{{ formatBytes(snapshot.stored_bytes) }}</strong>
        </span>
      </div>
    </div>

    <div class="flex shrink-0 items-center gap-1.5">
      <button
        type="button"
        :data-testid="`inspect-snap-${snapshot.snapshot_id}`"
        class="flex items-center gap-1 rounded-md border border-slate-700 bg-elevated px-2.5 py-1.5 text-[11px] text-slate-200 hover:border-live/60 hover:text-white cursor-pointer"
        @click="emit('inspect', snapshot)"
      >
        <FolderSearch :size="12" />
        内容
      </button>
      <button
        type="button"
        :data-testid="`diff-snap-${snapshot.snapshot_id}`"
        class="flex items-center gap-1 rounded-md border border-slate-700 bg-elevated px-2.5 py-1.5 text-[11px] text-slate-200 hover:bg-slate-700 cursor-pointer"
        @click="emit('diff', snapshot)"
      >
        <FileDiff :size="12" />
        差异
      </button>
      <button
        type="button"
        :data-testid="`restore-snap-${snapshot.snapshot_id}`"
        class="flex items-center gap-1 rounded-md border border-slate-700 bg-elevated px-2.5 py-1.5 text-[11px] text-slate-200 hover:border-brand hover:text-white cursor-pointer"
        @click="emit('restore', snapshot)"
      >
        <RotateCcw :size="12" />
        恢复
      </button>
    </div>
  </div>
</template>
