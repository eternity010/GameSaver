<script setup lang="ts">
import {
  CheckCircle2,
  Cloud,
  CloudOff,
  CloudUpload,
  Loader2,
  RefreshCw,
} from "lucide-vue-next";
import { computed } from "vue";
import { useLibraryStore } from "../../stores/library";
import { formatDagRelation, formatSyncOutcome, useSyncStore } from "../../stores/sync";
import { useToastStore } from "../../stores/toast";
import { useVaultStore } from "../../stores/vault";
import { extractErrorMessage, formatUnixTime } from "../../utils/format";

const library = useLibraryStore();
const vault = useVaultStore();
const sync = useSyncStore();
const toast = useToastStore();

const game = computed(() => vault.game);
const primaryRemote = computed(() => sync.primaryRemote);

const isSyncing = computed(() =>
  game.value ? sync.syncingGameIds.has(game.value.game_id) : false,
);
const isInspecting = computed(() =>
  game.value ? sync.inspectingGameIds.has(game.value.game_id) : false,
);
const activeStage = computed(() =>
  game.value ? sync.activeStageByGame[game.value.game_id] ?? null : null,
);
const lastFeedback = computed(() => {
  if (!game.value) return null;
  const fb = sync.lastFeedbackByGame[game.value.game_id];
  if (!fb) return null;
  // 若本地已产生新快照或切换了分支，旧的同步反馈已过期，自动隐藏避免与顶部状态徽章矛盾
  if (fb.branchName !== game.value.active_branch) return null;
  if (fb.headSnapshotId !== game.value.head_snapshot_id) return null;
  return fb;
});

const currentRef = computed(() => {
  if (!vault.syncRefs.length) return null;
  if (primaryRemote.value) {
    return (
      vault.syncRefs.find((r) => r.remoteId === primaryRemote.value?.remoteId) ??
      vault.syncRefs[0]
    );
  }
  return vault.syncRefs[0];
});

async function handleInspect() {
  if (!game.value) return;
  if (!primaryRemote.value) {
    toast.push("请先在「云同步」配置远端存储", "warn");
    library.setView("sync");
    return;
  }
  try {
    const rep = await sync.inspectGame(
      primaryRemote.value.remoteId,
      game.value.game_id,
      game.value.active_branch,
    );
    const info = formatDagRelation(rep.relation, primaryRemote.value.name);
    toast.push(info.text, info.tone);
  } catch (err) {
    toast.push(`检查云端状态失败：${extractErrorMessage(err)}`, "error");
  }
}

async function handleSync() {
  if (!game.value) return;
  if (!primaryRemote.value) {
    toast.push("请先在「云同步」配置远端存储", "warn");
    library.setView("sync");
    return;
  }
  try {
    const rep = await sync.runSync(
      primaryRemote.value.remoteId,
      game.value.game_id,
      game.value.active_branch,
      game.value.head_snapshot_id,
    );
    const info = formatSyncOutcome(rep.outcome, primaryRemote.value.name);
    toast.push(info.text, info.tone, 5000);
    await Promise.all([vault.loadWorkbench(game.value.game_id), library.loadGames()]);
  } catch (err) {
    toast.push(`云同步失败：${extractErrorMessage(err)}`, "error", 5000);
  }
}
</script>

<template>
  <div
    v-if="game"
    data-testid="branch-sync-bar"
    class="space-y-2.5 rounded-xl border border-slate-800 bg-surface p-4 text-xs"
  >
    <div class="flex flex-wrap items-center justify-between gap-3">
      <div class="flex flex-wrap items-center gap-2.5">
        <span class="flex items-center gap-1.5 font-semibold text-slate-200">
          <Cloud :size="14" class="text-live" />
          云同步状态
        </span>

        <span
          v-if="isSyncing"
          data-testid="sync-status-badge"
          class="inline-flex items-center gap-1.5 rounded-full bg-live/15 px-2.5 py-0.5 text-[11px] font-medium text-live"
        >
          <Loader2 :size="12" class="animate-spin" />
          {{ activeStage || "正在同步到云端..." }}
        </span>

        <span
          v-else-if="currentRef?.inSyncWithHead"
          data-testid="sync-status-badge"
          class="inline-flex items-center gap-1 rounded-full bg-guard/15 px-2.5 py-0.5 text-[11px] font-medium text-guard"
        >
          <CheckCircle2 :size="12" />
          已与云端同步
        </span>

        <span
          v-else-if="currentRef && game.head_snapshot_id"
          data-testid="sync-status-badge"
          class="inline-flex items-center gap-1 rounded-full bg-warn/15 px-2.5 py-0.5 text-[11px] font-medium text-warn"
        >
          <CloudUpload :size="12" />
          本地有新快照待上传
        </span>

        <span
          v-else-if="primaryRemote"
          data-testid="sync-status-badge"
          class="inline-flex items-center gap-1 rounded-full bg-elevated px-2.5 py-0.5 text-[11px] text-slate-300"
        >
          <CloudOff :size="12" />
          尚未同步到云端
        </span>

        <span
          v-else
          class="inline-flex items-center gap-1 rounded-full bg-elevated px-2.5 py-0.5 text-[11px] text-slate-400"
        >
          未配置云同步远端
        </span>

        <span v-if="currentRef" class="text-[11px] text-slate-400">
          远端 <strong class="text-slate-200">{{ currentRef.remoteName }}</strong>
          · 最近同步 {{ formatUnixTime(currentRef.lastSyncedAt) }}
          <span v-if="currentRef.remoteTipId" class="font-mono text-slate-500">
            (#{{ currentRef.remoteTipId.slice(0, 8) }})
          </span>
        </span>
        <span v-else-if="primaryRemote" class="text-[11px] text-slate-500">
          默认远端：{{ primaryRemote.name }} ({{ primaryRemote.driver }})
        </span>
      </div>

      <div class="flex shrink-0 items-center gap-2">
        <button
          type="button"
          :disabled="isInspecting || isSyncing || !primaryRemote"
          data-testid="inspect-cloud-btn"
          class="inline-flex items-center gap-1.5 rounded-lg border border-slate-700 bg-canvas px-3 py-1.5 text-xs text-slate-300 hover:bg-elevated disabled:opacity-45 cursor-pointer"
          @click="handleInspect"
        >
          <Loader2 v-if="isInspecting" :size="13" class="animate-spin" />
          <RefreshCw v-else :size="13" />
          {{ isInspecting ? "检查中..." : "检查云端" }}
        </button>

        <button
          type="button"
          :disabled="isSyncing || !primaryRemote"
          data-testid="sync-branch-btn"
          class="inline-flex items-center gap-1.5 rounded-lg bg-brand px-3.5 py-1.5 text-xs font-semibold text-white hover:bg-blue-500 disabled:opacity-45 cursor-pointer"
          @click="handleSync"
        >
          <Loader2 v-if="isSyncing" :size="13" class="animate-spin" />
          <CloudUpload v-else :size="13" />
          {{ isSyncing ? "正在同步..." : "同步当前分支" }}
        </button>
      </div>
    </div>

    <div
      v-if="lastFeedback && !isSyncing"
      data-testid="sync-last-feedback"
      :class="[
        'rounded-lg border px-3 py-1.5 text-[11px]',
        lastFeedback.tone === 'success'
          ? 'border-guard/30 bg-guard/10 text-emerald-200'
          : lastFeedback.tone === 'warn'
            ? 'border-warn/30 bg-warn/10 text-amber-200'
            : 'border-slate-800 bg-canvas text-slate-300',
      ]"
    >
      {{ lastFeedback.text }}
    </div>
  </div>
</template>
