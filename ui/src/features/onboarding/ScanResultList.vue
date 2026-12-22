<script setup lang="ts">
import { FolderCheck, ShieldCheck, Sparkles } from "lucide-vue-next";
import type { ScannedGamePreview } from "../../api/types";

export interface EditableScanItem {
  rowKey: string;
  preview: ScannedGamePreview;
  displayName: string;
  gameId: string;
}

const props = defineProps<{
  items: EditableScanItem[];
  selectedKeys: Set<string>;
  selectedLocalCount: number;
  hasManagedRoot: boolean;
  managedLibraryRoot: string | null;
  importToManaged: boolean;
}>();

const emit = defineEmits<{
  toggleSelect: [rowKey: string];
  updateDisplayName: [rowKey: string, val: string];
  updateGameId: [rowKey: string, val: string];
  "update:importToManaged": [val: boolean];
  configureManagedRoot: [];
}>();

function previewManagedDir(gameId: string): string {
  const root = props.managedLibraryRoot?.trim() ?? "";
  if (!root) return "";
  const sep = root.endsWith("\\") || root.endsWith("/") ? "" : "\\";
  return `${root}${sep}${gameId.trim() || "<game_id>"}`;
}

function summarizeScopes(preview: ScannedGamePreview): string[] {
  const scopes = preview.recognition.rule?.scopes ?? [];
  return scopes.map((s) => {
    if (s.kind !== "file") return `注册表 ${s.root}`;
    if (s.policy !== "whole_subtree" && s.include?.length) {
      const shown = s.include.slice(0, 3).join(", ");
      const more = s.include.length > 3 ? ` 等 ${s.include.length} 项` : "";
      return `${s.root} (${shown}${more})`;
    }
    return s.root;
  });
}
</script>

<template>
  <div
    v-if="items.length"
    class="mt-4 flex-1 space-y-2.5 overflow-y-auto rounded-lg border border-slate-800 bg-canvas p-3"
  >
    <div
      v-for="(entry, idx) in items"
      :key="entry.rowKey"
      class="space-y-2.5 rounded-lg border border-slate-800/90 bg-surface p-3 hover:border-slate-700"
    >
      <!-- 顶部：勾选框 + 平台标签 + 识别结果徽章 -->
      <div class="flex flex-wrap items-center justify-between gap-2">
        <label class="flex cursor-pointer items-center gap-2 text-xs text-slate-300">
          <input
            type="checkbox"
            :checked="selectedKeys.has(entry.rowKey)"
            class="h-4 w-4 accent-blue-500"
            @change="emit('toggleSelect', entry.rowKey)"
          />
          <span class="rounded bg-elevated px-1.5 py-0.5 text-[10px] font-semibold uppercase text-slate-300">
            {{ entry.preview.platformSource }}
          </span>
          <span class="truncate font-mono text-[11px] text-slate-400">
            {{ entry.preview.executableRel }}
          </span>
        </label>

        <span
          v-if="entry.preview.recognition.direct_activate"
          class="inline-flex shrink-0 items-center gap-1 rounded-full bg-guard/15 px-2.5 py-0.5 text-[11px] font-medium text-guard"
        >
          <ShieldCheck :size="12" />
          {{
            entry.preview.recognition.tier === "l0_manifest" ? "L0 知识库直通" : "L1 引擎直通"
          }}
          ({{ entry.preview.recognition.confidence }}%)
        </span>
        <span
          v-else
          class="inline-flex shrink-0 items-center gap-1 rounded-full bg-live/15 px-2.5 py-0.5 text-[11px] font-medium text-live"
        >
          <Sparkles :size="12" />
          首次游玩自动学习
        </span>
      </div>

      <!-- 核心：可编辑的游戏名称与 Game ID -->
      <div class="grid grid-cols-1 gap-2 sm:grid-cols-2">
        <label class="space-y-1">
          <span class="block text-[11px] font-medium text-slate-400">游戏名称（可修改）</span>
          <input
            :value="entry.displayName"
            :data-testid="`preview-display-name-${idx}`"
            type="text"
            placeholder="例如：尸姬之梦"
            class="w-full rounded-md border border-slate-700 bg-canvas px-2.5 py-1.5 text-xs font-medium text-white placeholder:text-slate-500 focus:border-brand focus:outline-none"
            @input="emit('updateDisplayName', entry.rowKey, ($event.target as HTMLInputElement).value)"
          />
        </label>

        <label class="space-y-1">
          <span class="block text-[11px] font-medium text-slate-400">
            Game ID（跨机唯一标识 / 托管目录名）
          </span>
          <input
            :value="entry.gameId"
            :data-testid="`preview-game-id-${idx}`"
            type="text"
            placeholder="仅字母/数字/-/_"
            class="w-full rounded-md border border-slate-700 bg-canvas px-2.5 py-1.5 font-mono text-xs text-blue-200 placeholder:text-slate-500 focus:border-brand focus:outline-none"
            @input="emit('updateGameId', entry.rowKey, ($event.target as HTMLInputElement).value)"
          />
        </label>
      </div>

      <!-- 依据、目标目录与已识别存档路径预览 -->
      <div class="space-y-1 text-[11px] text-slate-400">
        <div class="flex flex-wrap items-center gap-x-2 gap-y-0.5">
          <span class="text-slate-500">识别依据：{{ entry.preview.identityDetail }}</span>
          <span class="truncate font-mono text-[10px] text-slate-500">
            · 源目录 {{ entry.preview.installRoot }}
          </span>
        </div>

        <div
          v-if="entry.preview.platformSource === 'local' && importToManaged && hasManagedRoot"
          class="flex items-center gap-1 font-mono text-[10px] text-emerald-300/90"
        >
          <FolderCheck :size="11" class="shrink-0" />
          <span class="truncate">托管副本目标：{{ previewManagedDir(entry.gameId) }}</span>
        </div>

        <div
          v-if="summarizeScopes(entry.preview).length"
          class="flex flex-wrap items-center gap-1 pt-0.5"
        >
          <span class="text-[10px] text-slate-500">预识别存档：</span>
          <span
            v-for="scopeRoot in summarizeScopes(entry.preview)"
            :key="scopeRoot"
            class="rounded bg-canvas px-1.5 py-0.5 font-mono text-[10px] text-slate-300 ring-1 ring-slate-800"
          >
            {{ scopeRoot }}
          </span>
        </div>
      </div>
    </div>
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
