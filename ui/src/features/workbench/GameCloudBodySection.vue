<script setup lang="ts">
import { open as openDialog } from "@tauri-apps/plugin-dialog";
import {
  CloudDownload,
  FolderArchive,
  FolderOpen,
  Loader2,
  RefreshCw,
  Tag,
  Trash2,
  Upload,
} from "lucide-vue-next";
import { computed, ref, watch } from "vue";
import {
  bodyExtDeleteVersion,
  bodyExtListRemote,
  bodyExtPackageGame,
} from "../../api/commands";
import type { RemoteBodyManifest } from "../../api/types";
import TransferProgressCard from "../../components/TransferProgressCard.vue";
import { useInPlaceInstall } from "../../composables/useInPlaceInstall";
import { useBodyStore } from "../../stores/bodyStore";
import { useNotificationsStore } from "../../stores/notifications";
import { useSettingsStore } from "../../stores/settings";
import { useSyncStore } from "../../stores/sync";
import { useToastStore } from "../../stores/toast";
import { useVaultStore } from "../../stores/vault";
import { extractErrorMessage, formatBytes, formatUnixTime } from "../../utils/format";

const bodyStore = useBodyStore();
const notifications = useNotificationsStore();
const settings = useSettingsStore();
const sync = useSyncStore();
const toast = useToastStore();
const vault = useVaultStore();
const { installing, installCloudBody } = useInPlaceInstall();

const packaging = ref(false);
const loadingVersions = ref(false);
const fetchedVersions = ref<RemoteBodyManifest[] | null>(null);
const customTargetDir = ref("");
const uploadVersionLabel = ref("");
const deletingVersionId = ref<string | null>(null);
const confirmDeleteVersionId = ref<string | null>(null);

const game = computed(() => vault.game);
const remote = computed(() => sync.primaryRemote);
const cachedCard = computed(() =>
  bodyStore.cardForGame(remote.value?.remoteId, game.value?.game_id),
);
const versions = computed(() => fetchedVersions.value ?? cachedCard.value?.versions ?? []);

const uploadTask = computed(() =>
  game.value ? notifications.latestVisibleTaskForGame(game.value.game_id, "body_upload") : null,
);
const isUploadingBody = computed(
  () => packaging.value || uploadTask.value?.status === "running",
);

watch(
  () => game.value?.game_id,
  () => {
    fetchedVersions.value = null;
    customTargetDir.value = "";
    uploadVersionLabel.value = "";
    confirmDeleteVersionId.value = null;
  },
);

async function refreshVersions() {
  if (!game.value || !remote.value) return;
  loadingVersions.value = true;
  try {
    fetchedVersions.value = await bodyExtListRemote(remote.value.remoteId, game.value.game_id);
  } catch (err) {
    toast.push(`刷新云端版本失败：${extractErrorMessage(err)}`, "error");
  } finally {
    loadingVersions.value = false;
  }
}

async function handlePackageBody() {
  if (!game.value) return;
  if (!remote.value) {
    toast.push("请先在「云同步」配置并连接远端存储", "warn");
    return;
  }
  const gameId = game.value.game_id;
  const remoteId = remote.value.remoteId;
  const label = uploadVersionLabel.value.trim() || null;
  packaging.value = true;
  try {
    const manifest = await bodyExtPackageGame(remoteId, gameId, label);
    uploadVersionLabel.value = "";
    const tagText = manifest.version_label ? ` [${manifest.version_label}]` : "";
    toast.push(
      `纯净本体${tagText}已上传至云端（${manifest.file_count} 文件，归档 ${formatBytes(manifest.archive_bytes)}，已自动排除存档）`,
      "success",
    );
    await bodyStore.loadStore(remoteId, { forceRefresh: false }).catch(() => {});
    fetchedVersions.value = null;
  } catch (err) {
    toast.push(`打包上传失败：${extractErrorMessage(err)}`, "error");
  } finally {
    packaging.value = false;
  }
}

async function pickCustomTarget() {
  try {
    const picked = await openDialog({
      directory: true,
      multiple: false,
      title: "选择自定义安装目标目录（留空则使用统一单机托管库）",
    });
    if (typeof picked === "string" && picked) {
      customTargetDir.value = picked;
    }
  } catch (err) {
    toast.push(`打开目录选择器失败：${extractErrorMessage(err)}`, "error");
  }
}

async function handleInstallVersion(versionId: string) {
  if (!game.value) return;
  await installCloudBody(game.value.game_id, {
    versionId,
    customTargetDir: customTargetDir.value.trim() || null,
  });
}

async function handleDeleteVersion(versionId: string) {
  if (!game.value || !remote.value) return;
  if (confirmDeleteVersionId.value !== versionId) {
    confirmDeleteVersionId.value = versionId;
    return;
  }
  const gameId = game.value.game_id;
  const remoteId = remote.value.remoteId;
  deletingVersionId.value = versionId;
  try {
    await bodyExtDeleteVersion(remoteId, gameId, versionId);
    bodyStore.removeVersionLocally(remoteId, gameId, versionId);
    if (fetchedVersions.value) {
      fetchedVersions.value = fetchedVersions.value.filter((v) => v.version_id !== versionId);
    }
    confirmDeleteVersionId.value = null;
    toast.push(`已删除云端本体版本 ${versionId.slice(0, 12)}`, "info");
  } catch (err) {
    toast.push(`删除云端版本失败：${extractErrorMessage(err)}`, "error");
  } finally {
    deletingVersionId.value = null;
  }
}

async function handleCancelTransfer(transferId: string) {
  try {
    await notifications.cancelTransfer(transferId);
    toast.push("已请求取消上传并保留可用暂存检查点", "info");
  } catch (err) {
    toast.push(`取消失败：${extractErrorMessage(err)}`, "error");
  }
}

async function handleRetryTransfer(transferId: string) {
  try {
    const res = await notifications.retryTransfer(transferId);
    toast.push(`${res.gameName}：${res.stage}`, "success");
    if (remote.value) {
      await bodyStore.loadStore(remote.value.remoteId, { forceRefresh: false }).catch(() => {});
    }
  } catch (err) {
    toast.push(`续传失败：${extractErrorMessage(err)}`, "error");
  }
}

async function handleDiscardTransfer(transferId: string) {
  try {
    const res = await notifications.discardTransfer(transferId);
    toast.push(`已清理暂存归档（释放 ${formatBytes(res.reclaimedBytes)}）`, "info");
  } catch (err) {
    toast.push(`清理失败：${extractErrorMessage(err)}`, "error");
  }
}
</script>

<template>
  <div
    v-if="game && settings.settings.bodyArchiveExtensionEnabled"
    data-testid="game-cloud-body-section"
    class="rounded-xl border border-slate-800 bg-surface p-5 text-xs"
  >
    <div class="flex flex-wrap items-start justify-between gap-3">
      <div>
        <h4 class="flex items-center gap-1.5 text-sm font-semibold text-white">
          <FolderArchive :size="15" class="text-live" />
          云端纯净本体与版本管理
        </h4>
        <p class="mt-1 text-xs text-slate-400">
          打包自动排除所有受保护存档并同步封面与规则；换机或卸载后可在此或顶部直接原地安装指定版本。
        </p>
      </div>

      <div class="flex flex-wrap shrink-0 items-center gap-2">
        <button
          v-if="remote"
          type="button"
          :disabled="loadingVersions"
          data-testid="refresh-cloud-versions-btn"
          class="inline-flex items-center gap-1 rounded-lg border border-slate-700 bg-canvas px-2.5 py-2 text-xs text-slate-300 hover:bg-elevated disabled:opacity-45 cursor-pointer"
          @click="refreshVersions"
        >
          <RefreshCw :size="12" :class="{ 'animate-spin': loadingVersions }" />
          刷新版本
        </button>

        <input
          v-if="vault.localBodyPresent && remote"
          v-model="uploadVersionLabel"
          data-testid="cloud-upload-version-label"
          type="text"
          maxlength="64"
          :disabled="isUploadingBody"
          placeholder="版本标签（可选，如 v1.2）"
          class="w-44 rounded-lg border border-slate-700 bg-canvas px-2.5 py-1.5 text-xs text-white placeholder:text-slate-500 focus:border-brand focus:outline-none"
        />

        <button
          type="button"
          data-testid="env-upload-body-btn"
          :disabled="isUploadingBody || !vault.localBodyPresent || !remote"
          class="inline-flex items-center gap-1.5 rounded-lg border border-slate-700 bg-elevated px-3.5 py-2 text-xs font-semibold text-white hover:bg-slate-700 disabled:opacity-45 cursor-pointer"
          @click="handlePackageBody"
        >
          <Loader2 v-if="isUploadingBody" :size="13" class="animate-spin" />
          <Upload v-else :size="13" class="text-live" />
          {{
            isUploadingBody
              ? uploadTask
                ? `正在上传 (${uploadTask.percent}%)...`
                : "正在排除存档并上传..."
              : "上传纯净本体包"
          }}
        </button>
      </div>
    </div>

    <TransferProgressCard
      v-if="uploadTask"
      :task="uploadTask"
      :busy="Boolean(notifications.busyTransferIds[uploadTask.transferId])"
      :cancelling="Boolean(notifications.cancellingTransferIds[uploadTask.transferId])"
      test-id="body-upload-progress"
      class="mt-3"
      @cancel="handleCancelTransfer"
      @retry="handleRetryTransfer"
      @discard="handleDiscardTransfer"
    />

    <!-- 该游戏在云端的所有本体版本 -->
    <div v-if="versions.length" class="mt-4 space-y-2.5 border-t border-slate-800/80 pt-4">
      <div class="flex flex-wrap items-center justify-between gap-2">
        <div class="flex flex-wrap items-center gap-2">
          <span class="font-medium text-slate-300">云端可用版本（{{ versions.length }}）</span>
          <span v-if="versions.length > 1" class="text-[11px] text-slate-500">
            含 {{ versions.length - 1 }} 个历史旧版，确认新版稳定后可按需删除释放网盘空间
          </span>
        </div>
        <div class="flex items-center gap-1.5">
          <input
            v-model="customTargetDir"
            data-testid="env-custom-install-target"
            type="text"
            placeholder="自定义安装目录（留空进统一托管库）"
            class="w-64 rounded-md border border-slate-700 bg-canvas px-2.5 py-1 font-mono text-[11px] text-white placeholder:text-slate-500 focus:border-brand focus:outline-none"
          />
          <button
            type="button"
            class="rounded-md border border-slate-700 bg-canvas p-1.5 text-slate-300 hover:bg-elevated cursor-pointer"
            title="选择自定义安装目录"
            @click="pickCustomTarget"
          >
            <FolderOpen :size="12" />
          </button>
        </div>
      </div>

      <div class="space-y-1.5">
        <div
          v-for="(ver, idx) in versions"
          :key="ver.version_id"
          :data-testid="`cloud-version-row-${ver.version_id}`"
          class="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-slate-800 bg-canvas px-3 py-2.5"
        >
          <div class="min-w-0 space-y-0.5">
            <div class="flex flex-wrap items-center gap-2">
              <span
                v-if="ver.version_label"
                :data-testid="`cloud-version-label-${ver.version_id}`"
                class="inline-flex items-center gap-1 rounded-full bg-guard/15 px-2 py-0.5 text-[10px] font-semibold text-guard"
              >
                <Tag :size="10" />
                {{ ver.version_label }}
              </span>
              <span class="font-mono text-xs font-medium text-white">
                {{ ver.version_id.slice(0, 14) }}
              </span>
              <span
                v-if="idx === 0"
                class="rounded-full bg-brand/20 px-2 py-0.5 text-[10px] font-medium text-blue-300"
              >
                最新
              </span>
              <span class="text-[11px] text-slate-300">
                归档 {{ formatBytes(ver.archive_bytes) }} · 解压 {{ formatBytes(ver.total_raw_bytes) }}
              </span>
            </div>
            <div class="text-[11px] text-slate-500">
              {{ ver.file_count }} 个文件 · 启动器 {{ ver.executable_rel }} ·
              {{ formatUnixTime(ver.created_at) }}
            </div>
          </div>

          <div class="flex shrink-0 items-center gap-1.5">
            <button
              type="button"
              :disabled="installing"
              :data-testid="`install-version-btn-${ver.version_id}`"
              class="inline-flex items-center gap-1 rounded-md bg-brand px-2.5 py-1 text-[11px] font-semibold text-white hover:bg-blue-500 disabled:opacity-45 cursor-pointer"
              @click="handleInstallVersion(ver.version_id)"
            >
              <CloudDownload :size="12" />
              {{ vault.localBodyPresent ? "覆盖重装" : "安装此版本" }}
            </button>
            <button
              type="button"
              :disabled="deletingVersionId === ver.version_id"
              :data-testid="`delete-version-btn-${ver.version_id}`"
              class="inline-flex items-center gap-1 rounded-md border border-rose-500/35 bg-rose-500/10 px-2 py-1 text-[11px] text-rose-300 hover:bg-rose-500/20 disabled:opacity-45 cursor-pointer"
              @click="handleDeleteVersion(ver.version_id)"
            >
              <Trash2 :size="11" />
              {{ confirmDeleteVersionId === ver.version_id ? "确认删除" : "删除" }}
            </button>
          </div>
        </div>
      </div>
    </div>

    <div
      v-else
      class="mt-3 rounded-lg border border-dashed border-slate-800 bg-canvas px-3.5 py-2.5 text-[11px] text-slate-500"
    >
      {{
        remote
          ? "云端暂未检测到该游戏的本体包；若需跨机一键安装，可点击右上角「上传纯净本体包」。"
          : "配置并连接云端远端后，可在此管理该游戏的云端纯净本体。"
      }}
    </div>
  </div>
</template>
