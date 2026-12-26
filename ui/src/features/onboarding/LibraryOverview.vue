<script setup lang="ts">
import {
  AlertTriangle,
  ArrowUpDown,
  Cloud,
  CloudDownload,
  FolderSearch,
  GitBranch,
  ImagePlus,
  ShieldCheck,
  Sparkles,
  Star,
} from "lucide-vue-next";
import GameCoverThumb from "../../components/GameCoverThumb.vue";
import { useBodyStore } from "../../stores/bodyStore";
import { useLibraryStore } from "../../stores/library";
import { useSessionStore } from "../../stores/session";
import { useSyncStore } from "../../stores/sync";
import { formatBytes } from "../../utils/format";

const bodyStore = useBodyStore();
const library = useLibraryStore();
const session = useSessionStore();
const sync = useSyncStore();

const FILTER_LABELS: Record<string, string> = {
  playable: "可启动",
  uninstalled: "未安装",
  attention: "待处理",
};

function cloudSizeLabel(gameId: string): string | null {
  const card = bodyStore.cardForGame(sync.primaryRemote?.remoteId, gameId);
  return card ? formatBytes(card.latestArchiveBytes) : null;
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
            筛选：{{ FILTER_LABELS[library.filter] ?? library.filter }}（{{ library.filteredGames.length }}）· 显示全部
          </button>
        </div>
        <p class="mt-1 text-xs text-slate-400">
          零拷贝原地纳管 Steam / Epic / GOG / 本地目录游戏，L0/L1 命中即秒级守护，未知游戏首次游玩无感学习。
        </p>
      </div>
      <div class="flex shrink-0 flex-wrap items-center gap-2">
        <label class="inline-flex items-center gap-1.5 rounded-lg border border-slate-700/80 bg-canvas px-2.5 py-2 text-xs text-slate-300">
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

    <div v-else class="grid grid-cols-1 gap-4 sm:grid-cols-2 lg:grid-cols-3">
      <article
        v-for="game in library.filteredGames"
        :key="game.gameId"
        class="group flex flex-col justify-between overflow-hidden rounded-xl border border-slate-800/90 bg-surface transition hover:border-blue-500/50 hover:bg-elevated/60 cursor-pointer"
        @click="library.selectGame(game.gameId)"
      >
        <div>
          <div
            :class="[
              'relative aspect-[460/215] w-full overflow-hidden border-b border-slate-800/80',
              game.localBodyPresent === false ? 'opacity-65 grayscale-[45%]' : '',
            ]"
          >
            <GameCoverThumb
              :game-id="game.gameId"
              :display-name="game.displayName"
              size="card"
            />
            <div
              class="pointer-events-none absolute inset-x-0 bottom-0 h-12 bg-gradient-to-t from-surface/90 to-transparent"
            />
            <span
              class="absolute left-2.5 top-2.5 rounded bg-slate-950/75 px-1.5 py-0.5 text-[10px] font-medium uppercase text-slate-200 backdrop-blur-xs"
            >
              {{ game.platformSource }}
            </span>
            <div class="absolute right-2.5 top-2.5 flex items-center gap-1">
              <button
                type="button"
                :data-testid="`overview-fav-btn-${game.gameId}`"
                :title="library.isFavorite(game.gameId) ? '取消收藏置顶' : '收藏并置顶'"
                :class="[
                  'inline-flex items-center justify-center rounded-md bg-slate-950/75 p-1 backdrop-blur-xs transition cursor-pointer',
                  library.isFavorite(game.gameId)
                    ? 'text-amber-400 opacity-100'
                    : 'text-slate-300 opacity-0 hover:text-amber-300 group-hover:opacity-100',
                ]"
                @click.stop="library.toggleFavorite(game.gameId)"
              >
                <Star :size="12" :class="library.isFavorite(game.gameId) ? 'fill-amber-400' : ''" />
              </button>
              <button
                type="button"
                :data-testid="`overview-edit-cover-${game.gameId}`"
                class="inline-flex items-center gap-1 rounded-md bg-slate-950/75 px-2 py-1 text-[10px] font-medium text-slate-200 opacity-0 backdrop-blur-xs transition hover:bg-brand hover:text-white group-hover:opacity-100 cursor-pointer"
                @click.stop="library.openCoverPicker(game.gameId)"
              >
                <ImagePlus :size="11" />
                换封面
              </button>
            </div>
          </div>

          <div class="px-4 pt-3">
            <h3 class="truncate text-sm font-semibold text-white group-hover:text-blue-200">
              {{ game.displayName }}
            </h3>
            <p class="mt-0.5 truncate text-[11px] text-slate-500">
              {{ game.installRoot || "云端归档（本地未安装）" }}
            </p>
          </div>
        </div>

        <div class="mt-3 flex items-center justify-between border-t border-slate-800/80 px-4 py-3 text-xs">
          <span class="flex items-center gap-1 text-slate-400">
            <GitBranch :size="12" />
            {{ game.activeBranch }}
          </span>

          <span
            v-if="session.isGameRunning(game.gameId)"
            class="font-medium text-guard"
          >
            ● 运行中守护
          </span>
          <span
            v-else-if="game.hasConflictBranch"
            class="flex items-center gap-1 font-medium text-danger"
          >
            <AlertTriangle :size="13" />
            分叉冲突
          </span>
          <span
            v-else-if="game.pendingSuggestionCount > 0"
            class="flex items-center gap-1 font-medium text-warn"
          >
            <Sparkles :size="13" />
            待确认规则
          </span>
          <span
            v-else-if="library.isCloudUninstalled(game)"
            class="flex items-center gap-1 text-slate-300"
          >
            <CloudDownload v-if="cloudSizeLabel(game.gameId)" :size="13" class="text-brand" />
            <Cloud v-else :size="13" class="text-slate-400" />
            {{ cloudSizeLabel(game.gameId) ? `未安装 · ${cloudSizeLabel(game.gameId)}` : "未安装 · 云端归档" }}
          </span>
          <span
            v-else-if="game.localBodyPresent === false"
            class="flex items-center gap-1 font-medium text-warn"
          >
            <AlertTriangle :size="13" />
            路径缺失
          </span>
          <span
            v-else-if="game.hasActiveRule"
            class="flex items-center gap-1 text-guard/90"
          >
            <ShieldCheck :size="13" />
            已保护
          </span>
          <span v-else class="text-slate-400">首玩自动学习</span>
        </div>
      </article>
    </div>
    </div>
  </section>
</template>
