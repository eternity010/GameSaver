<script setup lang="ts">
import { ShieldCheck, Sparkles } from "lucide-vue-next";
import type { ScannedGamePreview } from "../../api/types";

defineProps<{
  results: ScannedGamePreview[];
  selectedIds: Set<string>;
  selectedLocalCount: number;
  hasManagedRoot: boolean;
  managedLibraryRoot: string | null;
  importToManaged: boolean;
}>();

const emit = defineEmits<{
  toggleSelect: [id: string];
  "update:importToManaged": [val: boolean];
  configureManagedRoot: [];
}>();
</script>

<template>
  <div
    v-if="results.length"
    class="mt-4 flex-1 space-y-2 overflow-y-auto rounded-lg border border-slate-800 bg-canvas p-3"
  >
    <label
      v-for="item in results"
      :key="item.suggestedGameId"
      class="flex cursor-pointer items-center justify-between gap-3 rounded-lg border border-slate-800/80 bg-surface px-3 py-2.5 hover:border-slate-700"
    >
      <div class="flex min-w-0 items-center gap-3">
        <input
          type="checkbox"
          :checked="selectedIds.has(item.suggestedGameId)"
          class="h-4 w-4 accent-blue-500"
          @change="emit('toggleSelect', item.suggestedGameId)"
        />
        <div class="min-w-0">
          <div class="flex items-center gap-1.5">
            <span class="truncate text-xs font-semibold text-white">{{ item.displayName }}</span>
            <span
              class="rounded bg-elevated px-1.5 py-0.5 text-[10px] uppercase text-slate-400"
            >
              {{ item.platformSource }}
            </span>
          </div>
          <div class="truncate text-[11px] text-slate-500">
            {{ item.executableRel }} · {{ item.installRoot }}
          </div>
          <div class="mt-0.5 truncate font-mono text-[10px] text-slate-500">
            ID: {{ item.suggestedGameId }} · {{ item.identityDetail }}
          </div>
        </div>
      </div>

      <span
        v-if="item.recognition.direct_activate"
        class="inline-flex shrink-0 items-center gap-1 rounded-full bg-guard/15 px-2.5 py-1 text-[11px] font-medium text-guard"
      >
        <ShieldCheck :size="12" />
        {{ item.recognition.tier === "l0_manifest" ? "L0 知识库直通" : "L1 引擎直通" }}
        ({{ item.recognition.confidence }}%)
      </span>
      <span
        v-else
        class="inline-flex shrink-0 items-center gap-1 rounded-full bg-live/15 px-2.5 py-1 text-[11px] font-medium text-live"
      >
        <Sparkles :size="12" />
        首次游玩自动学习
      </span>
    </label>
  </div>

  <div
    v-if="selectedLocalCount > 0"
    class="mt-3 flex flex-wrap items-center justify-between gap-2 rounded-lg border border-slate-800 bg-canvas/80 px-3 py-2 text-[11px]"
  >
    <label v-if="hasManagedRoot" class="flex cursor-pointer items-center gap-2 text-slate-200">
      <input
        :checked="importToManaged"
        data-testid="import-managed-checkbox"
        type="checkbox"
        class="h-3.5 w-3.5 accent-blue-500"
        @change="emit('update:importToManaged', ($event.target as HTMLInputElement).checked)"
      />
      <span>复制 {{ selectedLocalCount }} 款非官方单机游戏进统一托管库（保留原目录备份）</span>
    </label>
    <span v-if="hasManagedRoot" class="truncate font-mono text-[10px] text-slate-500">
      → {{ managedLibraryRoot }}
    </span>
    <template v-else>
      <span class="text-slate-400">
        未配置统一单机库目录，当前将原地索引；Steam 等官方平台始终原地零拷贝
      </span>
      <button
        type="button"
        class="text-brand hover:underline cursor-pointer"
        @click="emit('configureManagedRoot')"
      >
        去设置目录
      </button>
    </template>
  </div>
</template>
