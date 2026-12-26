<script setup lang="ts">
import { AlertTriangle, Cloud, LayoutGrid, Search, ShieldCheck, Sparkles } from "lucide-vue-next";
import GameCoverThumb from "../../components/GameCoverThumb.vue";
import { useLibraryStore, type LibraryFilter } from "../../stores/library";
import { useSessionStore } from "../../stores/session";

const library = useLibraryStore();
const session = useSessionStore();

function filterClass(mode: Exclude<LibraryFilter, "all">) {
  const active = library.filter === mode;
  return [
    "flex-1 inline-flex items-center justify-center gap-1 rounded px-1.5 py-1 text-[11px] font-medium transition-colors cursor-pointer whitespace-nowrap",
    active
      ? "bg-elevated text-white ring-1 ring-slate-600/80"
      : mode === "attention" && library.attentionCount > 0
        ? "text-amber-300 hover:bg-surface/80 hover:text-amber-200"
        : "text-slate-400 hover:text-slate-200",
  ];
}

function openAllOverview() {
  library.filter = "all";
  library.selectGame(null);
}
</script>

<template>
  <aside
    class="flex w-64 shrink-0 flex-col border-r border-slate-800/80 bg-rail"
    aria-label="游戏库侧栏"
  >
    <div class="space-y-2.5 border-b border-slate-800/70 p-3">
      <button
        type="button"
        class="flex w-full items-center justify-between rounded-md px-2.5 py-1.5 text-xs font-medium transition cursor-pointer"
        :class="
          library.activeView === 'library' && !library.selectedGameId && library.filter === 'all'
            ? 'bg-elevated text-white'
            : 'text-slate-300 hover:bg-surface'
        "
        @click="openAllOverview"
      >
        <span class="flex items-center gap-2">
          <LayoutGrid :size="14" class="text-slate-400" />
          游戏库总览
        </span>
        <span class="rounded bg-slate-800 px-1.5 py-0.5 text-[11px] text-slate-300">
          {{ library.games.length }}
        </span>
      </button>

      <div class="relative">
        <Search :size="14" class="pointer-events-none absolute left-2.5 top-2 text-slate-500" />
        <input
          v-model="library.searchQuery"
          type="text"
          placeholder="筛选游戏..."
          class="w-full rounded-md border border-slate-800 bg-canvas py-1.5 pl-8 pr-2.5 text-xs text-slate-100 placeholder:text-slate-500 focus:border-brand focus:outline-none"
        />
      </div>

      <div class="flex gap-1 rounded-md bg-canvas p-0.5">
        <button
          type="button"
          data-testid="rail-filter-playable"
          :class="filterClass('playable')"
          title="筛选本体已就绪且受保护的可启动游戏（再次点击恢复全部）"
          @click="library.toggleFilter('playable')"
        >
          可启动 {{ library.playableCount }}
        </button>
        <button
          type="button"
          data-testid="rail-filter-uninstalled"
          :class="filterClass('uninstalled')"
          title="筛选已卸载释放空间的云端归档游戏（再次点击恢复全部）"
          @click="library.toggleFilter('uninstalled')"
        >
          未安装 {{ library.uninstalledCount }}
        </button>
        <button
          type="button"
          data-testid="rail-filter-attention"
          :class="filterClass('attention')"
          title="筛选路径失效、云端冲突、待审规则或未受保护的游戏（再次点击恢复全部）"
          @click="library.toggleFilter('attention')"
        >
          <span
            v-if="library.attentionCount > 0"
            class="h-1.5 w-1.5 rounded-full bg-warn"
          />
          待处理 {{ library.attentionCount }}
        </button>
      </div>
    </div>

    <div class="flex-1 overflow-y-auto p-2 space-y-0.5">
      <div
        v-if="!library.filteredGames.length"
        class="px-3 py-8 text-center text-xs text-slate-500"
      >
        暂无匹配游戏
      </div>

      <button
        v-for="item in library.filteredGames"
        :key="item.gameId"
        type="button"
        class="group flex w-full items-center justify-between gap-2 rounded-md px-2.5 py-2 text-left text-xs transition cursor-pointer"
        :class="
          library.activeView === 'library' && library.selectedGameId === item.gameId
            ? 'bg-elevated text-white ring-1 ring-blue-500/40'
            : 'text-slate-300 hover:bg-surface'
        "
        @click="library.selectGame(item.gameId)"
      >
        <div class="flex min-w-0 flex-1 items-center gap-2.5">
          <div
            :class="[
              'h-6 w-11 shrink-0 overflow-hidden rounded border border-slate-700/70 transition',
              item.localBodyPresent === false ? 'opacity-55 grayscale-[55%]' : '',
            ]"
          >
            <GameCoverThumb
              :game-id="item.gameId"
              :display-name="item.displayName"
              size="rail"
            />
          </div>
          <div class="min-w-0 flex-1">
            <div
              :class="[
                'truncate font-medium',
                item.localBodyPresent === false && item.platformSource === 'managed_body'
                  ? 'text-slate-400'
                  : '',
              ]"
            >
              {{ item.displayName }}
            </div>
            <div class="mt-0.5 flex items-center gap-1.5 text-[10px] text-slate-500">
              <span>{{ item.activeBranch }}</span>
              <span
                v-if="session.activeSessions[item.gameId]?.mode === 'FullLearning'"
                class="font-semibold text-warn"
              >
                · 学习中
              </span>
              <span v-else-if="session.isGameRunning(item.gameId)" class="font-semibold text-guard">
                · 运行中
              </span>
              <span
                v-else-if="item.localBodyPresent === false && item.platformSource === 'managed_body'"
                :data-testid="`rail-uninstalled-tag-${item.gameId}`"
                class="text-slate-400"
              >
                · 未安装
              </span>
              <span
                v-else-if="item.localBodyPresent === false"
                :data-testid="`rail-missing-tag-${item.gameId}`"
                class="font-medium text-warn"
              >
                · 路径失效
              </span>
            </div>
          </div>
        </div>

        <div class="flex shrink-0 items-center gap-1">
          <span
            v-if="session.activeSessions[item.gameId]?.mode === 'FullLearning'"
            class="h-2 w-2 rounded-full bg-warn animate-pulse"
            title="正在通过 ETW 自动学习存档位置"
          />
          <span
            v-else-if="session.isGameRunning(item.gameId)"
            class="h-2 w-2 rounded-full bg-guard animate-pulse"
            title="运行中实时守护"
          />
          <AlertTriangle
            v-else-if="item.hasConflictBranch"
            :size="14"
            class="text-danger"
            title="存在多端分叉冲突"
          />
          <Sparkles
            v-else-if="item.pendingSuggestionCount > 0"
            :size="14"
            class="text-warn"
            title="有待确认的 L3 学习规则"
          />
          <Cloud
            v-else-if="item.localBodyPresent === false && item.platformSource === 'managed_body'"
            :size="14"
            class="text-slate-400"
            title="本地本体已卸载（存档与云端本体完整保留）"
          />
          <AlertTriangle
            v-else-if="item.localBodyPresent === false"
            :size="14"
            class="text-warn"
            title="游戏安装目录缺失，请重绑路径"
          />
          <ShieldCheck
            v-else-if="item.hasActiveRule"
            :size="14"
            class="text-guard/80"
            title="已受存档保护"
          />
          <span
            v-else
            class="h-2 w-2 rounded-full bg-slate-600"
            title="首次游玩将自动学习"
          />
        </div>
      </button>
    </div>
  </aside>
</template>
