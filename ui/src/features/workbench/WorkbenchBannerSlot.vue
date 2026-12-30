<script setup lang="ts">
import {
  AlertTriangle,
  Camera,
  CloudDownload,
  FolderOpen,
  FolderPlus,
  FolderSync,
  GitCompareArrows,
  Loader2,
  Radio,
  Sparkles,
  X,
} from "lucide-vue-next";
import { computed, ref, watch } from "vue";
import TransferProgressCard from "../../components/TransferProgressCard.vue";
import { useInPlaceInstall } from "../../composables/useInPlaceInstall";
import { useBodyStore } from "../../stores/bodyStore";
import { useLibraryStore } from "../../stores/library";
import { useNotificationsStore } from "../../stores/notifications";
import { useSessionStore } from "../../stores/session";
import { useSyncStore } from "../../stores/sync";
import { useToastStore } from "../../stores/toast";
import { useVaultStore } from "../../stores/vault";
import { extractErrorMessage, formatBytes } from "../../utils/format";

const emit = defineEmits<{ (e: "open-env-tab"): void }>();

const bodyStore = useBodyStore();
const library = useLibraryStore();
const notifications = useNotificationsStore();
const vault = useVaultStore();
const session = useSessionStore();
const sync = useSyncStore();
const toast = useToastStore();
const { installing, locating, installCloudBody, locateLocalExecutable } = useInPlaceInstall();

const busy = ref(false);
const dismissedBodyUpdateVer = ref<string | null>(null);

watch(
  () => vault.game?.game_id,
  () => {
    dismissedBodyUpdateVer.value = null;
  },
);

const conflictBranch = computed(
  () => vault.branches.find((b) => b.is_conflict) ?? null,
);
const topSuggestion = computed(() => vault.pendingSuggestions[0] ?? null);
const activeSession = computed(() =>
  vault.game ? session.activeSessions[vault.game.game_id] ?? null : null,
);
const isLearningActive = computed(() => activeSession.value?.mode === "FullLearning");
const installTask = computed(() =>
  vault.game ? notifications.latestVisibleTaskForGame(vault.game.game_id, "body_install") : null,
);
const showInstallProgress = computed(
  () => Boolean(installTask.value && installTask.value.status !== "done"),
);
const cloudBodyCard = computed(() =>
  bodyStore.cardForGame(sync.primaryRemote?.remoteId, vault.game?.game_id),
);
const isCloudUninstalled = computed(
  () =>
    Boolean(vault.game) &&
    !vault.localBodyPresent &&
    (vault.game?.platform_source === "managed_body" || !vault.game?.install_root.trim()),
);
const canInstallFromCloud = computed(
  () =>
    isCloudUninstalled.value &&
    (vault.game?.platform_source === "managed_body" || Boolean(cloudBodyCard.value)),
);
const isMissingInstallPath = computed(
  () => Boolean(vault.game) && !vault.localBodyPresent && !isCloudUninstalled.value,
);
const hasWorkspaceDiff = computed(
  () => vault.localBodyPresent && Boolean(vault.workspaceDiff?.has_changes),
);
const changedRegistryCount = computed(
  () => vault.workspaceDiff?.diff.changed_registries.length ?? 0,
);
const availableCloudBodyUpdate = computed(() => {
  if (!vault.game || !vault.localBodyPresent || vault.game.platform_source !== "managed_body") {
    return null;
  }
  const latest = cloudBodyCard.value?.versions?.[0];
  if (!latest || dismissedBodyUpdateVer.value === latest.version_id) return null;
  const meta = vault.installedBodyMeta;
  if (meta) {
    return meta.versionId !== latest.version_id && latest.created_at > meta.syncedAt ? latest : null;
  }
  // 兼容升级前尚未写入 versionId 的既有安装：仅当云端版本明显晚于本机最近更新时间才提示，零误报
  return latest.created_at > vault.game.updated_at + 60 ? latest : null;
});

const needsRuleGuidance = computed(
  () =>
    Boolean(
      vault.game &&
        vault.localBodyPresent &&
        !vault.activeRule &&
        !topSuggestion.value &&
        !isLearningActive.value,
    ),
);

async function openConflict() {
  if (!vault.game || !conflictBranch.value) return;
  const remoteId = sync.primaryRemote?.remoteId ?? "default";
  try {
    await sync.openConflict({
      remoteId,
      gameId: vault.game.game_id,
      localBranch: vault.game.active_branch,
      conflictBranch: conflictBranch.value.branch_name,
    });
  } catch (err) {
    toast.push(`加载冲突对比失败：${extractErrorMessage(err)}`, "error");
  }
}

async function quickCommitDiff() {
  if (!vault.game) return;
  busy.value = true;
  try {
    await vault.commitManual(vault.game.game_id, "同步工作区增量变更", false);
    toast.push("已将未提交存档变更纳入本地金库快照", "success");
    await library.loadGames();
  } catch (err) {
    toast.push(`快照失败：${extractErrorMessage(err)}`, "error");
  } finally {
    busy.value = false;
  }
}

async function handleCancelInstall(transferId: string) {
  try {
    await notifications.cancelTransfer(transferId);
    toast.flash("已发送取消指令，正在停止下载并保留可用检查点", "info");
  } catch (err) {
    toast.push(`取消失败：${extractErrorMessage(err)}`, "error");
  }
}

async function handleRetryInstall(transferId: string) {
  const gameId = vault.game?.game_id ?? null;
  try {
    const res = await notifications.retryTransfer(transferId);
    await library.loadGames();
    if (gameId) {
      void library.loadCover(gameId, true);
      if (vault.loadedGameId === gameId) await vault.loadWorkbench(gameId);
    }
    toast.push(`${res.gameName}：${res.stage}`, "success");
  } catch (err) {
    toast.push(`续传安装失败：${extractErrorMessage(err)}`, "error");
  }
}

async function handleDiscardInstall(transferId: string) {
  try {
    const res = await notifications.discardTransfer(transferId);
    toast.flash(`已清理安装暂存（释放 ${formatBytes(res.reclaimedBytes)}）`, "info");
  } catch (err) {
    toast.push(`清理失败：${extractErrorMessage(err)}`, "error");
  }
}
</script>

<template>
  <!-- 原地安装进度条：在游戏详情页直接看到 Steam 式下载/校验/解压/恢复进度 -->
  <TransferProgressCard
    v-if="showInstallProgress && installTask"
    :task="installTask"
    :busy="Boolean(notifications.busyTransferIds[installTask.transferId])"
    :cancelling="Boolean(notifications.cancellingTransferIds[installTask.transferId])"
    test-id="workbench-install-progress"
    @cancel="handleCancelInstall"
    @retry="handleRetryInstall"
    @discard="handleDiscardInstall"
  />

  <!-- 优先级槽位：同一时刻至多展示 1 条行动提示，杜绝提示条堆叠 -->
  <div
    v-else-if="conflictBranch"
    data-testid="banner-conflict"
    class="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-danger/40 bg-danger/10 px-4 py-3 text-xs"
  >
    <div class="flex items-center gap-2.5 text-rose-200">
      <AlertTriangle :size="16" class="shrink-0 text-danger" />
      <span>
        检测到多机云端分叉冲突分支
        <strong class="font-mono text-white">{{ conflictBranch.branch_name }}</strong>
        ，双方完整快照均已安全保留。
      </span>
    </div>
    <button
      type="button"
      data-testid="open-conflict-btn"
      class="flex items-center gap-1.5 rounded-lg bg-danger px-3 py-1.5 font-semibold text-white hover:bg-rose-500 cursor-pointer"
      @click="openConflict"
    >
      <GitCompareArrows :size="14" />
      打开双边冲突裁决
    </button>
  </div>

  <div
    v-else-if="topSuggestion"
    data-testid="banner-suggestion"
    class="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-warn/40 bg-warn/10 px-4 py-3 text-xs"
  >
    <div class="flex items-center gap-2.5 text-amber-100">
      <Sparkles :size="16" class="shrink-0 text-warn" />
      <span>
        L3 行为打分器已完成分析，发现
        <strong>{{ vault.pendingSuggestions.length }}</strong> 条待确认的存档路径建议。
      </span>
    </div>
    <button
      type="button"
      data-testid="open-suggestion-btn"
      class="rounded-lg bg-warn px-3 py-1.5 font-semibold text-slate-950 hover:bg-amber-400 cursor-pointer"
      @click="vault.suggestionSheetOpen = true"
    >
      查看打分依据并采纳
    </button>
  </div>

  <div
    v-else-if="isLearningActive"
    data-testid="banner-learning-active"
    class="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-live/40 bg-live/10 px-4 py-3 text-xs"
  >
    <div class="flex items-center gap-2.5 text-sky-100">
      <Radio :size="16" class="shrink-0 animate-pulse text-live" />
      <span>
        正在通过内核遥测自动学习「<strong class="text-white">{{ vault.game?.display_name }}</strong>」的存档位置——请进游戏正常存一次档后退出，系统将在退出瞬间分析并推送路径建议。
      </span>
    </div>
  </div>

  <div
    v-else-if="canInstallFromCloud && vault.game"
    data-testid="banner-body-uninstalled"
    class="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-slate-700/80 bg-surface px-4 py-3 text-xs"
  >
    <div class="flex items-center gap-2.5 text-slate-300">
      <CloudDownload :size="16" class="shrink-0 text-brand" />
      <span>
        本地游戏本体未安装，历史存档快照与云端规则均已安全保留；点击右侧按钮即可直接原地下载安装并自动恢复最新存档。
      </span>
    </div>
    <button
      type="button"
      :disabled="installing"
      data-testid="banner-install-body-btn"
      class="inline-flex items-center gap-1.5 rounded-lg bg-brand px-3 py-1.5 font-semibold text-white hover:bg-blue-500 disabled:opacity-55 cursor-pointer"
      @click="installCloudBody(vault.game.game_id)"
    >
      <Loader2 v-if="installing" :size="13" class="animate-spin" />
      <CloudDownload v-else :size="14" />
      {{
        installing
          ? "准备安装中..."
          : cloudBodyCard
            ? `立即安装 (${formatBytes(cloudBodyCard.latestArchiveBytes)})`
            : "立即安装"
      }}
    </button>
  </div>

  <div
    v-else-if="isCloudUninstalled && vault.game"
    data-testid="banner-cloud-placeholder"
    class="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-slate-700/80 bg-surface px-4 py-3 text-xs"
  >
    <div class="flex items-center gap-2.5 text-slate-300">
      <FolderOpen :size="16" class="shrink-0 text-brand" />
      <span>
        该游戏已从云端同步存档规则（无云端本体包，如 Steam 游戏）；在本机安装游戏后定位其启动程序即可无缝接续云端存档。
      </span>
    </div>
    <button
      type="button"
      :disabled="locating"
      data-testid="banner-locate-local-btn"
      class="inline-flex items-center gap-1.5 rounded-lg bg-brand px-3 py-1.5 font-semibold text-white hover:bg-blue-500 disabled:opacity-55 cursor-pointer"
      @click="locateLocalExecutable(vault.game.game_id, vault.game.display_name)"
    >
      <FolderOpen :size="14" />
      定位本机 .exe
    </button>
  </div>

  <div
    v-else-if="isMissingInstallPath"
    data-testid="banner-path-missing"
    class="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-warn/40 bg-warn/10 px-4 py-3 text-xs"
  >
    <div class="flex items-center gap-2.5 text-amber-100">
      <AlertTriangle :size="16" class="shrink-0 text-warn" />
      <span>
        未在当前目录检测到游戏启动程序，可能已被移动或更换盘符；请重新绑定安装目录以恢复存档守护。
      </span>
    </div>
    <button
      type="button"
      class="inline-flex items-center gap-1.5 rounded-lg bg-warn px-3 py-1.5 font-semibold text-slate-950 hover:bg-amber-400 cursor-pointer"
      @click="emit('open-env-tab')"
    >
      <FolderSync :size="14" />
      重绑安装目录
    </button>
  </div>

  <div
    v-else-if="hasWorkspaceDiff"
    data-testid="banner-workspace-diff"
    class="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-live/35 bg-live/10 px-4 py-3 text-xs"
  >
    <div class="flex items-center gap-2.5 text-sky-100">
      <Camera :size="16" class="shrink-0 text-live" />
      <span>
        检测到工作区存在未提交存档改动（新增
        {{ vault.workspaceDiff?.diff.added_files.length ?? 0 }} / 修改
        {{ vault.workspaceDiff?.diff.modified_files.length ?? 0 }} / 删除
        {{ vault.workspaceDiff?.diff.removed_files.length ?? 0
        }}<template v-if="changedRegistryCount > 0"> / 注册表 {{ changedRegistryCount }}</template
        >）。
      </span>
    </div>
    <button
      type="button"
      :disabled="busy"
      class="rounded-lg bg-live px-3 py-1.5 font-semibold text-slate-950 hover:bg-sky-300 disabled:opacity-50 cursor-pointer"
      @click="quickCommitDiff"
    >
      一键生成快照
    </button>
  </div>

  <div
    v-else-if="availableCloudBodyUpdate && vault.game"
    data-testid="banner-cloud-body-update"
    class="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-brand/40 bg-brand/10 px-4 py-3 text-xs"
  >
    <div class="flex items-center gap-2.5 text-blue-100">
      <CloudDownload :size="16" class="shrink-0 text-brand" />
      <span>
        云端已有更新的纯净本体
        <strong v-if="availableCloudBodyUpdate.version_label" class="text-white">
          「{{ availableCloudBodyUpdate.version_label }}」
        </strong>
        （归档 {{ formatBytes(availableCloudBodyUpdate.archive_bytes) }}），覆盖升级会自动保护并还原存档。
      </span>
    </div>
    <div class="flex items-center gap-1.5">
      <button
        type="button"
        :disabled="installing"
        data-testid="banner-upgrade-body-btn"
        class="inline-flex items-center gap-1.5 rounded-lg bg-brand px-3 py-1.5 font-semibold text-white hover:bg-blue-500 disabled:opacity-55 cursor-pointer"
        @click="installCloudBody(vault.game.game_id, { versionId: availableCloudBodyUpdate.version_id })"
      >
        <Loader2 v-if="installing" :size="13" class="animate-spin" />
        <CloudDownload v-else :size="14" />
        {{ installing ? "正在准备升级..." : "一键覆盖升级本体" }}
      </button>
      <button
        type="button"
        data-testid="banner-dismiss-body-update-btn"
        title="本次会话暂不提醒"
        class="rounded-md p-1.5 text-blue-200/70 hover:bg-brand/20 hover:text-white cursor-pointer"
        @click="dismissedBodyUpdateVer = availableCloudBodyUpdate.version_id"
      >
        <X :size="13" />
      </button>
    </div>
  </div>

  <div
    v-else-if="needsRuleGuidance"
    data-testid="banner-needs-rule"
    class="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-warn/35 bg-warn/10 px-4 py-3 text-xs"
  >
    <div class="flex items-center gap-2.5 text-amber-100">
      <Sparkles :size="16" class="shrink-0 text-warn" />
      <span>
        尚未识别到该游戏的存档路径：直接<strong>启动游戏并存盘退出</strong>即可自动学习并推送规则；若你已知存档位置，也可直接手动指定。
      </span>
    </div>
    <button
      type="button"
      data-testid="banner-open-rule-editor-btn"
      class="inline-flex items-center gap-1.5 rounded-lg bg-warn px-3 py-1.5 font-semibold text-slate-950 hover:bg-amber-400 cursor-pointer"
      @click="vault.ruleEditorOpen = true"
    >
      <FolderPlus :size="14" />
      手动指定存档目录
    </button>
  </div>
</template>
