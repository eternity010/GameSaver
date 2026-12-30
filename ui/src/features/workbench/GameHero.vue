<script setup lang="ts">
import {
  Camera, CheckCircle2, CloudDownload, FolderOpen, FolderSync, GitBranch,
  ImagePlus, Loader2, Play, Radio, ShieldAlert, ShieldCheck, Sparkles, Square,
} from "lucide-vue-next";
import { computed, ref } from "vue";
import GameCoverThumb from "../../components/GameCoverThumb.vue";
import { useInPlaceInstall } from "../../composables/useInPlaceInstall";
import { useBodyStore } from "../../stores/bodyStore";
import { useLibraryStore } from "../../stores/library";
import { useNotificationsStore } from "../../stores/notifications";
import { useSessionStore } from "../../stores/session";
import { formatPreLaunchSyncToast, formatSyncOutcome, useSyncStore } from "../../stores/sync";
import { useToastStore } from "../../stores/toast";
import { useVaultStore } from "../../stores/vault";
import { extractErrorMessage, formatBytes } from "../../utils/format";
import GameHeroGearMenu from "./GameHeroGearMenu.vue";

const emit = defineEmits<{
  (e: "export-ludusavi"): void;
  (e: "open-env-tab"): void;
  (e: "open-install-dir"): void;
  (e: "open-update-body"): void;
}>();

const bodyStore = useBodyStore();
const library = useLibraryStore();
const notifications = useNotificationsStore();
const vault = useVaultStore();
const session = useSessionStore();
const sync = useSyncStore();
const toast = useToastStore();
const { installing, locating, installCloudBody, locateLocalExecutable } = useInPlaceInstall();

const launching = ref(false);
const forceStopping = ref(false);
const snapshotting = ref(false);

const game = computed(() => vault.game);
const cloudBodyCard = computed(() =>
  bodyStore.cardForGame(sync.primaryRemote?.remoteId, game.value?.game_id),
);
const installTask = computed(() =>
  game.value ? notifications.latestVisibleTaskForGame(game.value.game_id, "body_install") : null,
);
const isInstallingBody = computed(
  () => installing.value || installTask.value?.status === "running",
);
const isCloudUninstalled = computed(
  () =>
    Boolean(game.value) &&
    !vault.localBodyPresent &&
    (game.value?.platform_source === "managed_body" || !game.value?.install_root.trim()),
);
const canInstallFromCloud = computed(
  () =>
    isCloudUninstalled.value &&
    (game.value?.platform_source === "managed_body" || Boolean(cloudBodyCard.value)),
);
const isMissingInstallPath = computed(
  () => Boolean(game.value) && !vault.localBodyPresent && !isCloudUninstalled.value,
);
const heroCover = computed(() =>
  game.value ? library.coversByGameId[game.value.game_id] ?? null : null,
);
const activeSession = computed(() =>
  game.value ? session.activeSessions[game.value.game_id] ?? null : null,
);
const isBusy = computed(() =>
  game.value ? vault.busyGameIds.has(game.value.game_id) : false,
);
const isSyncing = computed(() =>
  game.value ? sync.syncingGameIds.has(game.value.game_id) : false,
);
const primarySyncRef = computed(() => {
  if (!vault.syncRefs.length) return null;
  if (sync.primaryRemote) {
    return (
      vault.syncRefs.find((r) => r.remoteId === sync.primaryRemote?.remoteId) ??
      vault.syncRefs[0]
    );
  }
  return vault.syncRefs[0];
});

async function handleLaunch() {
  if (!game.value) return;
  launching.value = true;
  try {
    const res = await session.launchGame(game.value.game_id, false);
    if (res.kind === "blocked_by_cloud_conflict") {
      toast.push("检测到未解决云端冲突，请先完成冲突裁决后再启动", "warn");
      const conflictBranch = res.conflictBranches[0];
      if (conflictBranch && sync.primaryRemote) {
        await sync.openConflict({
          remoteId: sync.primaryRemote.remoteId,
          gameId: game.value.game_id,
          localBranch: game.value.active_branch,
          conflictBranch,
        });
      }
      return;
    }
    const syncToast = formatPreLaunchSyncToast(res.preLaunchSync);
    if (syncToast) toast.push(syncToast.text, syncToast.tone, 5000);
    await session.refresh();
    await vault.loadWorkbench(game.value.game_id);
  } catch (err) {
    toast.push(`启动失败：${extractErrorMessage(err)}`, "error");
  } finally {
    launching.value = false;
  }
}

async function handleForceStop() {
  if (!game.value || !activeSession.value) return;
  forceStopping.value = true;
  try {
    await session.forceStopSession(game.value.game_id);
    await Promise.all([vault.loadWorkbench(game.value.game_id), library.loadGames()]);
    toast.flash("已结束当前守护会话", "info");
  } catch (err) {
    toast.push(`结束守护失败：${extractErrorMessage(err)}`, "error");
  } finally {
    forceStopping.value = false;
  }
}

async function handleManualSnapshot() {
  if (!game.value) return;
  snapshotting.value = true;
  try {
    const snap = await vault.commitManual(game.value.game_id, "手动安全快照", false);
    if (snap) {
      toast.push("已生成手动快照", "success");
      await library.loadGames();
    } else {
      toast.flash("当前工作区较最新快照无变化，已跳过重复写入", "info");
    }
  } catch (err) {
    toast.push(`快照失败：${extractErrorMessage(err)}`, "error");
  } finally {
    snapshotting.value = false;
  }
}

async function handleQuickSync() {
  if (!game.value) return;
  const remote = sync.primaryRemote;
  if (!remote) {
    toast.push("请先在云同步页面配置远端存储", "warn");
    library.setView("sync");
    return;
  }
  try {
    const rep = await sync.runSync(
      remote.remoteId,
      game.value.game_id,
      game.value.active_branch,
      game.value.head_snapshot_id,
    );
    const info = formatSyncOutcome(rep.outcome, remote.name);
    toast.push(info.text, info.tone, 5000);
    await Promise.all([vault.loadWorkbench(game.value.game_id), library.loadGames()]);
  } catch (err) {
    toast.push(`云同步失败：${extractErrorMessage(err)}`, "error", 5000);
  }
}
</script>

<template>
  <section
    v-if="game"
    class="relative overflow-hidden rounded-xl border border-slate-800 bg-surface p-5"
  >
    <!-- 封面柔光氛围背景 -->
    <img
      v-if="heroCover?.dataUrl"
      :src="heroCover.dataUrl"
      alt=""
      aria-hidden="true"
      class="pointer-events-none absolute inset-0 h-full w-full scale-110 object-cover opacity-15 blur-2xl"
    />

    <div class="relative flex flex-wrap items-center justify-between gap-4">
      <div class="flex min-w-0 flex-1 items-center gap-4">
        <button
          type="button"
          data-testid="hero-cover-edit-btn"
          title="点击设置或更换游戏封面"
          :class="[
            'group/cover relative h-[86px] w-[184px] shrink-0 overflow-hidden rounded-lg border border-slate-700/80 shadow-lg cursor-pointer',
            !vault.localBodyPresent ? 'opacity-75 grayscale-[35%]' : '',
          ]"
          @click="library.openCoverPicker(game.game_id)"
        >
          <GameCoverThumb
            :game-id="game.game_id"
            :display-name="game.display_name"
            size="hero"
          />
          <div
            class="absolute inset-0 flex items-center justify-center gap-1 bg-slate-950/65 text-[11px] font-medium text-white opacity-0 transition group-hover/cover:opacity-100"
          >
            <ImagePlus :size="13" />
            更换封面
          </div>
        </button>

        <div class="min-w-0 flex-1 space-y-2">
      <div class="flex flex-wrap items-center gap-2.5">
        <h1 class="truncate text-xl font-semibold text-white">{{ game.display_name }}</h1>
        <span
          class="rounded bg-elevated px-2 py-0.5 text-[11px] font-medium uppercase text-slate-300"
        >
          {{ game.platform_source }}
        </span>
        <span
          class="inline-flex items-center gap-1 rounded-full bg-brand/15 px-2.5 py-0.5 text-[11px] font-medium text-blue-300"
        >
          <GitBranch :size="11" />
          {{ game.active_branch }}
        </span>
        <span
          v-if="activeSession && activeSession.mode === 'FullLearning'"
          data-testid="live-session-pill"
          class="inline-flex items-center gap-1.5 rounded-full bg-warn/15 px-2.5 py-0.5 text-[11px] font-medium text-warn"
        >
          <Radio :size="12" class="animate-pulse" />
          自动学习存档中 · 退出后生成规则
        </span>
        <span
          v-else-if="activeSession"
          data-testid="live-session-pill"
          class="inline-flex items-center gap-1.5 rounded-full bg-live/15 px-2.5 py-0.5 text-[11px] font-medium text-live"
        >
          <Radio :size="12" class="animate-pulse" />
          守护运行中 · 热备 {{ activeSession.autosave_count }} 次
        </span>
        <span
          v-else-if="isCloudUninstalled"
          data-testid="hero-uninstalled-badge"
          class="inline-flex items-center gap-1 rounded-full bg-slate-700/60 px-2.5 py-0.5 text-[11px] font-medium text-slate-300"
        >
          <CloudDownload :size="12" />
          {{ canInstallFromCloud ? "未安装 · 云端可下载" : "未安装 · 仅云存档" }}
        </span>
        <span
          v-else-if="isMissingInstallPath"
          data-testid="hero-missing-path-badge"
          class="inline-flex items-center gap-1 rounded-full bg-warn/15 px-2.5 py-0.5 text-[11px] font-medium text-warn"
        >
          <ShieldAlert :size="12" />
          安装路径失效
        </span>
        <span
          v-else-if="vault.activeRule"
          class="inline-flex items-center gap-1 rounded-full bg-guard/15 px-2.5 py-0.5 text-[11px] font-medium text-guard"
        >
          <ShieldCheck :size="12" />
          已受保护
        </span>
        <span
          v-else
          class="inline-flex items-center gap-1 rounded-full bg-warn/15 px-2.5 py-0.5 text-[11px] font-medium text-warn"
        >
          <Sparkles :size="12" />
          待首玩自动学习
        </span>
        <span
          v-if="isSyncing"
          class="inline-flex items-center gap-1 rounded-full bg-live/15 px-2.5 py-0.5 text-[11px] font-medium text-live"
        >
          <Loader2 :size="11" class="animate-spin" />
          云端同步中...
        </span>
        <span
          v-else-if="primarySyncRef?.inSyncWithHead"
          class="inline-flex items-center gap-1 rounded-full bg-guard/15 px-2.5 py-0.5 text-[11px] font-medium text-guard"
        >
          <CheckCircle2 :size="12" />
          云端已同步 ({{ primarySyncRef.remoteName }})
        </span>
      </div>

      <p class="truncate font-mono text-xs text-slate-400/80">
        {{
          game.install_root
            ? `${game.install_root} \\ ${game.executable_rel}`
            : cloudBodyCard
              ? `云端纯净本体就绪 · ${formatBytes(cloudBodyCard.latestArchiveBytes)}（${cloudBodyCard.latestFileCount} 个文件）`
              : "尚未绑定本机目录（云端跨机归档）"
        }}
      </p>
        </div>
      </div>

      <div class="flex shrink-0 items-center gap-2">
      <button
        v-if="canInstallFromCloud"
        type="button"
        :disabled="isInstallingBody"
        data-testid="hero-install-body-btn"
        class="flex items-center gap-1.5 rounded-lg bg-brand px-4 py-2 text-xs font-semibold text-white transition hover:bg-blue-500 disabled:opacity-55 cursor-pointer"
        @click="installCloudBody(game.game_id)"
      >
        <Loader2 v-if="isInstallingBody" :size="14" class="animate-spin" />
        <CloudDownload v-else :size="14" />
        {{
          isInstallingBody
            ? installTask
              ? `安装中 (${installTask.percent}%)`
              : "准备安装中..."
            : cloudBodyCard
              ? `安装游戏 (${formatBytes(cloudBodyCard.latestArchiveBytes)})`
              : "安装游戏"
        }}
      </button>
      <button
        v-else-if="isCloudUninstalled"
        type="button"
        :disabled="locating"
        data-testid="hero-locate-local-btn"
        class="flex items-center gap-1.5 rounded-lg bg-brand px-4 py-2 text-xs font-semibold text-white transition hover:bg-blue-500 disabled:opacity-55 cursor-pointer"
        @click="locateLocalExecutable(game.game_id, game.display_name)"
      >
        <FolderOpen :size="14" />
        {{ locating ? "正在定位..." : "定位本机目录" }}
      </button>
      <button
        v-else-if="isMissingInstallPath"
        type="button"
        data-testid="rebind-missing-root-btn"
        class="flex items-center gap-1.5 rounded-lg bg-warn px-4 py-2 text-xs font-semibold text-slate-950 transition hover:bg-amber-400 cursor-pointer"
        @click="emit('open-env-tab')"
      >
        <FolderSync :size="14" />
        重绑安装目录
      </button>
      <button
        v-else
        type="button"
        :disabled="launching || Boolean(activeSession)"
        data-testid="launch-game-btn"
        class="flex items-center gap-1.5 rounded-lg bg-guard px-4 py-2 text-xs font-semibold text-slate-950 transition hover:bg-emerald-400 disabled:opacity-45 cursor-pointer"
        @click="handleLaunch"
      >
        <Play :size="14" />
        {{
          launching
            ? "同步云端并启动..."
            : activeSession
              ? activeSession.mode === "FullLearning"
                ? "正在学习中"
                : "运行守护中"
              : "启动游戏"
        }}
      </button>

      <button
        v-if="activeSession"
        type="button"
        :disabled="forceStopping"
        data-testid="force-stop-session-btn"
        title="若游戏已退出但状态未释放，可点击强制结束守护并立即收尾"
        class="flex items-center gap-1 rounded-lg border border-warn/40 bg-warn/10 px-2.5 py-2 text-xs font-medium text-warn transition hover:bg-warn/20 disabled:opacity-45 cursor-pointer"
        @click="handleForceStop"
      >
        <Square :size="12" />
        结束守护
      </button>

      <button
        type="button"
        :disabled="snapshotting || isBusy || !vault.activeRule || !vault.localBodyPresent"
        data-testid="manual-snapshot-btn"
        :title="vault.localBodyPresent ? '立即为当前存档生成快照' : '本地本体未安装，已禁用快照以保护历史存档'"
        class="flex items-center gap-1.5 rounded-lg border border-slate-700 bg-elevated px-3.5 py-2 text-xs font-medium text-slate-100 hover:bg-slate-700/80 disabled:opacity-45 cursor-pointer"
        @click="handleManualSnapshot"
      >
        <Camera :size="14" />
        立即手动快照
      </button>

      <GameHeroGearMenu
        :game-id="game.game_id"
        :can-open-dir="vault.localBodyPresent"
        :can-update-body="!['steam', 'epic', 'gog'].includes(game.platform_source)"
        @edit-cover="library.openCoverPicker(game.game_id)"
        @quick-sync="handleQuickSync"
        @export-ludusavi="emit('export-ludusavi')"
        @open-install-dir="emit('open-install-dir')"
        @update-body="emit('open-update-body')"
        @open-env-tab="emit('open-env-tab')"
      />
      </div>
    </div>
  </section>
</template>
