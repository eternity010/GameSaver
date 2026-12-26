<script setup lang="ts">
import {
  AlertTriangle,
  Cloud,
  CloudDownload,
  GitBranch,
  ImagePlus,
  ShieldCheck,
  Sparkles,
  Star,
} from "lucide-vue-next";
import type { GameListItem } from "../../api/types";
import GameCoverThumb from "../../components/GameCoverThumb.vue";
import { useBodyStore } from "../../stores/bodyStore";
import { useLibraryStore } from "../../stores/library";
import { useSessionStore } from "../../stores/session";
import { useSyncStore } from "../../stores/sync";
import { formatBytes } from "../../utils/format";

const props = defineProps<{
  game: GameListItem;
}>();

const bodyStore = useBodyStore();
const library = useLibraryStore();
const session = useSessionStore();
const sync = useSyncStore();

function cloudSizeLabel(gameId: string): string | null {
  const card = bodyStore.cardForGame(sync.primaryRemote?.remoteId, gameId);
  return card ? formatBytes(card.latestArchiveBytes) : null;
}
</script>

<template>
  <article
    :data-testid="`overview-card-${props.game.gameId}`"
    class="group flex flex-col justify-between overflow-hidden rounded-xl border border-slate-800/90 bg-surface transition hover:border-blue-500/50 hover:bg-elevated/60 cursor-pointer"
    @click="library.selectGame(props.game.gameId)"
  >
    <div>
      <div
        :class="[
          'relative aspect-[460/215] w-full overflow-hidden border-b border-slate-800/80',
          props.game.localBodyPresent === false ? 'opacity-65 grayscale-[45%]' : '',
        ]"
      >
        <GameCoverThumb
          :game-id="props.game.gameId"
          :display-name="props.game.displayName"
          size="card"
        />
        <div
          class="pointer-events-none absolute inset-x-0 bottom-0 h-12 bg-gradient-to-t from-surface/90 to-transparent"
        />
        <span
          class="absolute left-2.5 top-2.5 rounded bg-slate-950/75 px-1.5 py-0.5 text-[10px] font-medium uppercase text-slate-200 backdrop-blur-xs"
        >
          {{ props.game.platformSource }}
        </span>
        <div class="absolute right-2.5 top-2.5 flex items-center gap-1">
          <button
            type="button"
            :data-testid="`overview-fav-btn-${props.game.gameId}`"
            :title="library.isFavorite(props.game.gameId) ? '取消收藏置顶' : '收藏并置顶'"
            :class="[
              'inline-flex items-center justify-center rounded-md bg-slate-950/75 p-1 backdrop-blur-xs transition cursor-pointer',
              library.isFavorite(props.game.gameId)
                ? 'text-amber-400 opacity-100'
                : 'text-slate-300 opacity-0 hover:text-amber-300 group-hover:opacity-100',
            ]"
            @click.stop="library.toggleFavorite(props.game.gameId)"
          >
            <Star
              :size="12"
              :class="library.isFavorite(props.game.gameId) ? 'fill-amber-400' : ''"
            />
          </button>
          <button
            type="button"
            :data-testid="`overview-edit-cover-${props.game.gameId}`"
            class="inline-flex items-center gap-1 rounded-md bg-slate-950/75 px-2 py-1 text-[10px] font-medium text-slate-200 opacity-0 backdrop-blur-xs transition hover:bg-brand hover:text-white group-hover:opacity-100 cursor-pointer"
            @click.stop="library.openCoverPicker(props.game.gameId)"
          >
            <ImagePlus :size="11" />
            换封面
          </button>
        </div>
      </div>

      <div class="px-4 pt-3">
        <h3 class="truncate text-sm font-semibold text-white group-hover:text-blue-200">
          {{ props.game.displayName }}
        </h3>
        <p class="mt-0.5 truncate text-[11px] text-slate-500">
          {{ props.game.installRoot || "云端归档（本地未安装）" }}
        </p>
      </div>
    </div>

    <div class="mt-3 flex items-center justify-between border-t border-slate-800/80 px-4 py-3 text-xs">
      <span class="flex items-center gap-1 text-slate-400">
        <GitBranch :size="12" />
        {{ props.game.activeBranch }}
      </span>

      <span v-if="session.isGameRunning(props.game.gameId)" class="font-medium text-guard">
        ● 运行中守护
      </span>
      <span
        v-else-if="props.game.hasConflictBranch"
        class="flex items-center gap-1 font-medium text-danger"
      >
        <AlertTriangle :size="13" />
        分叉冲突
      </span>
      <span
        v-else-if="props.game.pendingSuggestionCount > 0"
        class="flex items-center gap-1 font-medium text-warn"
      >
        <Sparkles :size="13" />
        待确认规则
      </span>
      <span
        v-else-if="library.isCloudUninstalled(props.game)"
        class="flex items-center gap-1 text-slate-300"
      >
        <CloudDownload v-if="cloudSizeLabel(props.game.gameId)" :size="13" class="text-brand" />
        <Cloud v-else :size="13" class="text-slate-400" />
        {{
          cloudSizeLabel(props.game.gameId)
            ? `未安装 · ${cloudSizeLabel(props.game.gameId)}`
            : "未安装 · 云端归档"
        }}
      </span>
      <span
        v-else-if="props.game.localBodyPresent === false"
        class="flex items-center gap-1 font-medium text-warn"
      >
        <AlertTriangle :size="13" />
        路径缺失
      </span>
      <span
        v-else-if="props.game.hasActiveRule"
        class="flex items-center gap-1 text-guard/90"
      >
        <ShieldCheck :size="13" />
        已保护
      </span>
      <span v-else class="text-slate-400">首玩自动学习</span>
    </div>
  </article>
</template>
