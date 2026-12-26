<script setup lang="ts">
import { ArrowUpDown, Cloud, FolderSearch } from "lucide-vue-next";
import { computed } from "vue";
import { useLibraryStore } from "../../stores/library";
import LibraryOverviewCard from "./LibraryOverviewCard.vue";

const library = useLibraryStore();

const FILTER_LABELS: Record<string, string> = {
  playable: "可启动",
  uninstalled: "未安装",
  attention: "待处理",
};

const installedGames = computed(() =>
  library.filteredGames.filter((g) => !library.isUninstalled(g)),
);
const uninstalledGames = computed(() =>
  library.filteredGames.filter((g) => library.isUninstalled(g)),
);
const splitUninstalledAtBottom = computed(
  () =>
    library.filter === "all" &&
    installedGames.value.length > 0 &&
    uninstalledGames.value.length > 0,
);

function resetToAll() {
  library.filter = "all";
  library.searchQuery = "";
}
</script>

<template>
  <section class="flex-1 overflow-y-auto p-6">
    <div class="mx-auto max-w-6xl space-y-6">
      <div
        class="flex flex-wrap items-center justify-between gap-4 rounded-xl border border-slate-800 bg-surface p-5"
      >
        <div>
          <div class="flex items-center gap-2.5">
            <h1 class="text-xl font-semibold text-white">游戏库总览</h1>
            <button
              v-if="library.filter !== 'all'"
              type="button"
              data-testid="overview-clear-filter-btn"
              class="inline-flex items-center gap-1 rounded-full border border-slate-700 bg-elevated px-2.5 py-0.5 text-[11px] font-medium text-slate-200 hover:border-brand hover:text-white cursor-pointer"
              @click="library.filter = 'all'"
            >
              筛选：{{ FILTER_LABELS[library.filter] ?? library.filter }}（{{
                library.filteredGames.length
              }}）· 显示全部
            </button>
          </div>
          <p class="mt-1 text-xs text-slate-400">
            零拷贝原地纳管 Steam / Epic / GOG / 本地目录游戏，L0/L1 命中即秒级守护，未知游戏首次游玩无感学习。
          </p>
        </div>
        <div class="flex shrink-0 flex-wrap items-center gap-2">
          <label
            class="inline-flex items-center gap-1.5 rounded-lg border border-slate-700/80 bg-canvas px-2.5 py-2 text-xs text-slate-300"
          >
            <ArrowUpDown :size="13" class="text-slate-400" />
            <select
              v-model="library.sortBy"
              data-testid="overview-sort-select"
              class="bg-transparent text-xs text-white focus:outline-none cursor-pointer"
            >
              <option value="activity" class="bg-surface">最近活跃</option>
              <option value="name" class="bg-surface">名称 A–Z</option>
              <option value="added" class="bg-surface">最近添加</option>
              <option value="playable" class="bg-surface">可启动优先</option>
            </select>
          </label>
          <button
            type="button"
            class="flex items-center gap-2 rounded-lg bg-brand px-4 py-2 text-sm font-medium text-white transition hover:bg-blue-500 cursor-pointer"
            @click="library.scanDialogOpen = true"
          >
            <FolderSearch :size="16" />
            扫描 / 添加游戏
          </button>
        </div>
      </div>

      <div
        v-if="!library.games.length"
        class="flex flex-col items-center justify-center rounded-xl border border-dashed border-slate-800 bg-surface/50 px-6 py-16 text-center"
      >
        <FolderSearch :size="36" class="text-slate-500" />
        <h2 class="mt-3 text-base font-medium text-slate-200">还没有纳管的游戏</h2>
        <p class="mt-1 max-w-md text-xs text-slate-400">
          点击「扫描 / 添加游戏」指向你的 Steam 库或本地游戏文件夹，零复制即可立即开启存档版本保护。
        </p>
      </div>

      <div
        v-else-if="!library.filteredGames.length"
        data-testid="overview-empty-filter"
        class="flex flex-col items-center justify-center rounded-xl border border-dashed border-slate-800 bg-surface/50 px-6 py-14 text-center"
      >
        <Cloud v-if="library.filter === 'playable' && library.uninstalledCount > 0" :size="34" class="text-slate-500" />
        <FolderSearch v-else :size="34" class="text-slate-500" />
        <h2 class="mt-3 text-base font-medium text-slate-200">
          <template v-if="library.searchQuery.trim()">未找到匹配「{{ library.searchQuery.trim() }}」的游戏</template>
          <template v-else-if="library.filter !== 'all'">
            当前「{{ FILTER_LABELS[library.filter] ?? library.filter }}」分类下暂无游戏
          </template>
          <template v-else>暂无可展示的游戏</template>
        </h2>
        <p class="mt-1 max-w-md text-xs text-slate-400">
          <template v-if="library.filter === 'playable' && library.uninstalledCount > 0 && !library.searchQuery.trim()">
            你有 {{ library.uninstalledCount }} 款云端归档游戏尚未在本机安装，可随时点进后一键下载安装或定位本机目录。
          </template>
          <template v-else-if="library.filter === 'playable' && library.attentionCount > 0 && !library.searchQuery.trim()">
            当前有 {{ library.attentionCount }} 款待处理游戏，完成规则确认或路径修复后即可进入「可启动」。
          </template>
          <template v-else>
            可切换至其它分类或清空筛选条件查看全部 {{ library.games.length }} 款游戏。
          </template>
        </p>
        <div class="mt-4 flex flex-wrap items-center justify-center gap-2">
          <button
            v-if="library.searchQuery.trim() && library.filter !== 'all'"
            type="button"
            data-testid="overview-search-in-all-btn"
            class="rounded-lg bg-brand px-3.5 py-1.5 text-xs font-medium text-white hover:bg-blue-500 cursor-pointer"
            @click="library.filter = 'all'"
          >
            在全部游戏中搜索「{{ library.searchQuery.trim() }}」
          </button>
          <button
            v-if="!library.searchQuery.trim() && library.filter === 'playable' && library.uninstalledCount > 0"
            type="button"
            data-testid="overview-jump-uninstalled-btn"
            class="rounded-lg bg-brand px-3.5 py-1.5 text-xs font-medium text-white hover:bg-blue-500 cursor-pointer"
            @click="library.filter = 'uninstalled'"
          >
            查看未安装（{{ library.uninstalledCount }}）
          </button>
          <button
            v-if="!library.searchQuery.trim() && library.filter === 'playable' && library.attentionCount > 0"
            type="button"
            data-testid="overview-jump-attention-btn"
            class="rounded-lg border border-amber-500/40 bg-amber-500/15 px-3.5 py-1.5 text-xs font-medium text-amber-200 hover:bg-amber-500/25 cursor-pointer"
            @click="library.filter = 'attention'"
          >
            查看待处理（{{ library.attentionCount }}）
          </button>
          <button
            type="button"
            data-testid="overview-reset-all-btn"
            class="rounded-lg border border-slate-700 bg-elevated px-3.5 py-1.5 text-xs font-medium text-slate-200 hover:border-brand hover:text-white cursor-pointer"
            @click="resetToAll"
          >
            查看全部游戏（{{ library.games.length }}）
          </button>
        </div>
      </div>

      <template v-else-if="splitUninstalledAtBottom">
        <div
          data-testid="overview-installed-grid"
          class="grid grid-cols-1 gap-4 sm:grid-cols-2 lg:grid-cols-3"
        >
          <LibraryOverviewCard
            v-for="game in installedGames"
            :key="game.gameId"
            :game="game"
          />
        </div>

        <div data-testid="overview-uninstalled-section" class="space-y-4 pt-2">
          <div class="flex items-center gap-3">
            <span class="inline-flex items-center gap-1.5 text-xs font-semibold text-slate-400">
              <Cloud :size="14" class="text-slate-500" />
              未安装 · 云端归档
            </span>
            <span class="rounded bg-slate-800/90 px-1.5 py-0.5 font-mono text-[11px] text-slate-400">
              {{ uninstalledGames.length }}
            </span>
            <div class="h-px flex-1 bg-slate-800/80" />
          </div>

          <div class="grid grid-cols-1 gap-4 sm:grid-cols-2 lg:grid-cols-3">
            <LibraryOverviewCard
              v-for="game in uninstalledGames"
              :key="game.gameId"
              :game="game"
            />
          </div>
        </div>
      </template>

      <div v-else class="grid grid-cols-1 gap-4 sm:grid-cols-2 lg:grid-cols-3">
        <LibraryOverviewCard
          v-for="game in library.filteredGames"
          :key="game.gameId"
          :game="game"
        />
      </div>
    </div>
  </section>
</template>
