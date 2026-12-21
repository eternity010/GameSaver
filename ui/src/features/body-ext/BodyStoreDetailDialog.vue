<script setup lang="ts">
import { open as openDialog } from "@tauri-apps/plugin-dialog";
import {
  DialogClose,
  DialogContent,
  DialogDescription,
  DialogOverlay,
  DialogPortal,
  DialogRoot,
  DialogTitle,
} from "reka-ui";
import { CheckCircle2, Download, FolderOpen, HardDrive, Loader2, Package, Trash2, X } from "lucide-vue-next";
import { computed, ref, watch } from "vue";
import { bodyExtDeleteVersion, bodyExtInstall } from "../../api/commands";
import type { StoreBodyCardView } from "../../api/types";
import GameCoverThumb from "../../components/GameCoverThumb.vue";
import TransferProgressCard from "../../components/TransferProgressCard.vue";
import { useLibraryStore } from "../../stores/library";
import { useNotificationsStore } from "../../stores/notifications";
import { useSettingsStore } from "../../stores/settings";
import { useToastStore } from "../../stores/toast";
import { extractErrorMessage, formatBytes, formatUnixTime } from "../../utils/format";

const props = defineProps<{
  card: StoreBodyCardView | null;
  open: boolean;
  remoteId: string;
}>();

const emit = defineEmits<{
  "update:open": [val: boolean];
  installed: [];
  deleted: [];
}>();

const library = useLibraryStore();
const notifications = useNotificationsStore();
const settings = useSettingsStore();
const toast = useToastStore();

const selectedVersionId = ref("");
const customTargetDir = ref("");
const installing = ref(false);
const deletingVersionId = ref<string | null>(null);
const confirmDeleteVersionId = ref<string | null>(null);

const installTask = computed(() =>
  props.card ? notifications.latestVisibleTaskForGame(props.card.gameId, "body_install") : null,
);
const isInstalling = computed(
  () => installing.value || installTask.value?.status === "running",
);

watch(
  [() => props.card?.gameId ?? null, () => props.open] as const,
  ([gameId, isOpen]) => {
    if (isOpen && gameId && props.card) {
      selectedVersionId.value = props.card.latestVersionId || props.card.versions[0]?.version_id || "";
      customTargetDir.value = "";
      confirmDeleteVersionId.value = null;
    }
  },
  { immediate: true },
);
watch(
  () => props.card?.versions,
  (versions) => {
    if (!versions?.length) { selectedVersionId.value = ""; return; }
    if (!versions.some((v) => v.version_id === selectedVersionId.value)) {
      selectedVersionId.value = props.card?.latestVersionId || versions[0].version_id;
    }
  },
);

const selectedVersion = computed(
  () =>
    props.card?.versions.find((v) => v.version_id === selectedVersionId.value) ??
    props.card?.versions[0] ??
    null,
);

const defaultTargetPreview = computed(() => {
  if (!props.card) return "";
  if (customTargetDir.value.trim()) return customTargetDir.value.trim();
  const root = settings.settings.managedLibraryRoot?.trim();
  if (root) {
    const sep = root.endsWith("\\") || root.endsWith("/") ? "" : "\\";
    return `${root}${sep}${props.card.gameId}`;
  }
  return props.card.localInstallRoot ?? "未配置统一单机库目录，请在下方指定目标目录";
});

async function pickCustomTarget() {
  try {
    const picked = await openDialog({ directory: true, multiple: false, title: "选择自定义安装目标目录" });
    if (typeof picked === "string" && picked) customTargetDir.value = picked;
  } catch (err) {
    toast.push(`打开目录选择器失败：${extractErrorMessage(err)}`, "error");
  }
}

async function handleInstall() {
  if (!props.card || !selectedVersionId.value) return;
  const gameId = props.card.gameId;
  const remoteId = props.remoteId;
  const versionId = selectedVersionId.value;
  const override = customTargetDir.value.trim() || null;
  if (!override && !settings.settings.managedLibraryRoot?.trim() && !props.card.localInstallRoot) {
    toast.push("请先在「设置」中配置统一单机游戏库根目录，或在此指定安装目标目录", "warn");
    return;
  }
  installing.value = true;
  try {
    const res = await bodyExtInstall(remoteId, gameId, versionId, override);
    await library.loadGames();
    void library.loadCover(gameId, true);
    const extras: string[] = [];
    if (res.ruleImported) extras.push("已自动同步存档规则");
    if (res.savesRestored) extras.push("已恢复云端最新存档");
    if (res.safetySnapshotId) extras.push("已先留存替换前安全快照");
    const suffix = extras.length ? `（${extras.join("、")}）` : "";
    toast.push(`已校验并安装 ${res.install.extracted_files} 个本体文件至 ${res.install.install_dir}${suffix}`, "success");
    emit("installed");
    emit("update:open", false);
  } catch (err) {
    toast.push(`下载安装失败：${extractErrorMessage(err)}`, "error");
  } finally {
    installing.value = false;
  }
}

async function handleCancelInstall(transferId: string) {
  try {
    await notifications.cancelTransfer(transferId);
    toast.push("已请求取消安装任务", "info");
  } catch (err) {
    toast.push(`取消失败：${extractErrorMessage(err)}`, "error");
  }
}

async function handleRetryInstall(transferId: string) {
  const gameId = props.card?.gameId ?? null;
  try {
    const res = await notifications.retryTransfer(transferId);
    await library.loadGames();
    if (gameId) void library.loadCover(gameId, true);
    toast.push(`${res.gameName}：${res.stage}`, "success");
    emit("installed");
    emit("update:open", false);
  } catch (err) {
    toast.push(`续传安装失败：${extractErrorMessage(err)}`, "error");
  }
}

async function handleDiscardInstall(transferId: string) {
  try {
    const res = await notifications.discardTransfer(transferId);
    toast.push(`已清理暂存（释放 ${formatBytes(res.reclaimedBytes)}）`, "info");
  } catch (err) {
    toast.push(`清理失败：${extractErrorMessage(err)}`, "error");
  }
}

async function handleDeleteVersion(versionId: string) {
  if (!props.card) return;
  if (confirmDeleteVersionId.value !== versionId) {
    confirmDeleteVersionId.value = versionId;
    return;
  }
  const gameId = props.card.gameId;
  const remoteId = props.remoteId;
  deletingVersionId.value = versionId;
  try {
    await bodyExtDeleteVersion(remoteId, gameId, versionId);
    toast.push(`已删除云端本体版本 ${versionId}`, "info");
    confirmDeleteVersionId.value = null;
    emit("deleted");
  } catch (err) {
    toast.push(`删除云端版本失败：${extractErrorMessage(err)}`, "error");
  } finally {
    deletingVersionId.value = null;
  }
}
</script>

<template>
  <DialogRoot :open="open && Boolean(card)" @update:open="emit('update:open', $event)">
    <DialogPortal>
      <DialogOverlay class="fixed inset-0 z-40 bg-black/75 backdrop-blur-xs" />
      <DialogContent
        v-if="card"
        data-testid="body-store-detail-dialog"
        class="fixed left-1/2 top-1/2 z-50 flex max-h-[86vh] w-full max-w-2xl -translate-x-1/2 -translate-y-1/2 flex-col overflow-hidden rounded-xl border border-slate-700/80 bg-surface shadow-2xl focus:outline-none"
      >
        <!-- 封面头图 -->
        <div class="relative h-44 w-full shrink-0 overflow-hidden bg-slate-900">
          <GameCoverThumb
            :game-id="card.gameId"
            :display-name="card.displayName"
            :cover-override="card.cover"
            size="hero"
          />
          <div class="absolute inset-0 bg-gradient-to-t from-surface via-surface/40 to-transparent" />
          <DialogClose
            class="absolute right-3 top-3 rounded-lg bg-black/55 p-1.5 text-slate-200 hover:bg-black/80 cursor-pointer"
            aria-label="关闭详情"
          >
            <X :size="16" />
          </DialogClose>
          <div class="absolute bottom-3 left-5 right-5 flex items-end justify-between gap-3">
            <div class="min-w-0">
              <span
                :class="[
                  'inline-flex items-center gap-1 rounded-full px-2.5 py-0.5 text-[11px] font-semibold',
                  card.localBodyPresent
                    ? 'bg-guard/20 text-guard'
                    : card.inLocalLibrary
                      ? 'bg-amber-500/20 text-amber-300'
                      : 'bg-brand/25 text-blue-200',
                ]"
              >
                <CheckCircle2 v-if="card.localBodyPresent" :size="12" />
                {{ card.localBodyPresent ? "已在游戏库" : card.inLocalLibrary ? "本地本体已卸载" : "云端可下载" }}
              </span>
              <DialogTitle class="mt-1 truncate text-lg font-bold text-white">
                {{ card.displayName }}
              </DialogTitle>
              <DialogDescription class="truncate font-mono text-[11px] text-slate-300">
                {{ card.gameId }} · {{ card.executableRel }}
              </DialogDescription>
            </div>
          </div>
        </div>

        <!-- 主内容区 -->
        <div class="flex-1 space-y-4 overflow-y-auto p-5 text-xs">
          <div class="grid grid-cols-3 gap-3">
            <div class="rounded-lg border border-slate-800 bg-canvas p-3">
              <div class="text-[11px] text-slate-400">云端版本数</div>
              <div class="mt-1 text-base font-bold text-white">{{ card.versionCount }}</div>
            </div>
            <div class="rounded-lg border border-slate-800 bg-canvas p-3">
              <div class="text-[11px] text-slate-400">游戏文件</div>
              <div class="mt-1 text-base font-bold text-white">
                {{ selectedVersion?.file_count ?? card.latestFileCount }}
              </div>
            </div>
            <div class="rounded-lg border border-slate-800 bg-canvas p-3">
              <div class="text-[11px] text-slate-400">安装后体积</div>
              <div class="mt-1 text-base font-bold text-white">
                {{ formatBytes(selectedVersion?.total_raw_bytes ?? card.latestTotalRawBytes) }}
              </div>
            </div>
          </div>

          <!-- 云端版本选择 -->
          <div>
            <div class="mb-2 flex items-center gap-1.5 font-semibold text-slate-200">
              <Package :size="14" class="text-live" />
              选择云端纯净本体版本（打包时已自动排除存档）
            </div>
            <div class="space-y-2">
              <div
                v-for="(v, idx) in card.versions"
                :key="v.version_id"
                :class="[
                  'flex items-center justify-between gap-3 rounded-lg border px-3 py-2.5 transition',
                  selectedVersionId === v.version_id
                    ? 'border-brand/70 bg-brand/10'
                    : 'border-slate-800 bg-canvas hover:border-slate-700',
                ]"
              >
                <label class="flex min-w-0 flex-1 cursor-pointer items-center gap-2.5">
                  <input
                    v-model="selectedVersionId"
                    :value="v.version_id"
                    :data-testid="`version-radio-${v.version_id}`"
                    type="radio"
                    class="accent-blue-500"
                  />
                  <div class="min-w-0">
                    <div class="flex items-center gap-2">
                      <span class="truncate font-mono font-semibold text-white">
                        {{ v.version_id }}
                      </span>
                      <span
                        v-if="idx === 0"
                        class="rounded bg-guard/15 px-1.5 py-0.5 text-[10px] font-medium text-guard"
                      >
                        最新
                      </span>
                    </div>
                    <div class="mt-0.5 text-[11px] text-slate-400">
                      {{ formatUnixTime(v.created_at) }} · 归档 {{ formatBytes(v.archive_bytes) }} ·
                      {{ v.file_count }} 文件
                    </div>
                  </div>
                </label>

                <button
                  type="button"
                  :data-testid="`delete-version-${v.version_id}`"
                  :disabled="deletingVersionId === v.version_id"
                  :class="[
                    'inline-flex shrink-0 items-center gap-1 rounded-md px-2.5 py-1 text-[11px] font-medium cursor-pointer',
                    confirmDeleteVersionId === v.version_id
                      ? 'bg-rose-600 text-white hover:bg-rose-500'
                      : 'border border-slate-700 text-slate-400 hover:border-rose-500/50 hover:text-rose-300',
                  ]"
                  @click="handleDeleteVersion(v.version_id)"
                >
                  <Trash2 :size="12" />
                  {{
                    deletingVersionId === v.version_id
                      ? "删除中..."
                      : confirmDeleteVersionId === v.version_id
                        ? "确认删除"
                        : "删除"
                  }}
                </button>
              </div>
            </div>
          </div>

          <!-- 安装目标目录 -->
          <div class="space-y-1.5 rounded-lg border border-slate-800 bg-canvas p-3">
            <div class="flex items-center gap-1.5 text-[11px] font-medium text-slate-300">
              <HardDrive :size="13" class="text-brand" />
              安装位置：<span class="truncate font-mono text-slate-400">{{ defaultTargetPreview }}</span>
            </div>
            <div class="flex gap-2">
              <input
                v-model="customTargetDir"
                data-testid="store-custom-target-input"
                type="text"
                placeholder="留空则默认安装到统一单机托管库；如需自定义目录可在此填写"
                class="flex-1 rounded-lg border border-slate-700 bg-surface px-3 py-1.5 font-mono text-[11px] text-white placeholder:text-slate-500"
              />
              <button
                type="button"
                class="inline-flex items-center gap-1 rounded-lg border border-slate-700 bg-elevated px-2.5 py-1.5 text-[11px] text-slate-200 hover:bg-slate-700 cursor-pointer"
                @click="pickCustomTarget"
              >
                <FolderOpen :size="12" />
                浏览
              </button>
            </div>
          </div>
          <TransferProgressCard
            v-if="installTask"
            :task="installTask"
            :busy="Boolean(notifications.busyTransferIds[installTask.transferId])"
            :cancelling="Boolean(notifications.cancellingTransferIds[installTask.transferId])"
            test-id="body-install-progress"
            @cancel="handleCancelInstall"
            @retry="handleRetryInstall"
            @discard="handleDiscardInstall"
          />
        </div>

        <!-- 底部安装操作栏 -->
        <div class="flex items-center justify-between gap-3 border-t border-slate-800 px-5 py-3 text-xs">
          <span class="text-[11px] text-slate-400">
            安装后自动校验 BLAKE3、导入云端存档规则并恢复最新云端存档
          </span>
          <button
            type="button"
            data-testid="store-install-body-btn"
            :disabled="isInstalling || !selectedVersionId"
            class="inline-flex shrink-0 items-center gap-1.5 rounded-lg bg-guard px-4 py-2 font-semibold text-slate-950 hover:bg-emerald-400 disabled:opacity-50 cursor-pointer"
            @click="handleInstall"
          >
            <Loader2 v-if="isInstalling" :size="14" class="animate-spin" />
            <Download v-else :size="14" />
            {{
              isInstalling
                ? installTask
                  ? `下载安装中 (${installTask.percent}%)`
                  : "正在下载校验并安装..."
                : card.localBodyPresent
                  ? "下载并替换本地本体（保留存档）"
                  : "下载并安装到统一库"
            }}
          </button>
        </div>
      </DialogContent>
    </DialogPortal>
  </DialogRoot>
</template>
