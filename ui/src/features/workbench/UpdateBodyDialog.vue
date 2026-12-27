<script setup lang="ts">
import type { UnlistenFn } from "@tauri-apps/api/event";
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
import {
  FileCode2,
  FolderOpen,
  FolderSync,
  Loader2,
  Search,
  X,
} from "lucide-vue-next";
import { computed, onUnmounted, ref, watch } from "vue";
import {
  bodyExtPackageGame,
  libraryApplyBodyUpdate,
  libraryPreviewBodyUpdate,
} from "../../api/commands";
import { APP_EVENTS, onAppEvent } from "../../api/events";
import type {
  BodyUpdateMode,
  BodyUpdatePreview,
  BodyUpdateProgressEvent,
} from "../../api/types";
import { useBodyStore } from "../../stores/bodyStore";
import { useLibraryStore } from "../../stores/library";
import { useSettingsStore } from "../../stores/settings";
import { useSyncStore } from "../../stores/sync";
import { useToastStore } from "../../stores/toast";
import { useVaultStore } from "../../stores/vault";
import { extractErrorMessage, formatBytes } from "../../utils/format";
import UpdateBodyPreviewPanel from "./UpdateBodyPreviewPanel.vue";

const props = defineProps<{
  open: boolean;
}>();

const emit = defineEmits<{
  (e: "update:open", val: boolean): void;
  (e: "updated-open-env"): void;
}>();

const bodyStore = useBodyStore();
const library = useLibraryStore();
const settings = useSettingsStore();
const sync = useSyncStore();
const toast = useToastStore();
const vault = useVaultStore();

const sourcePath = ref("");
const preview = ref<BodyUpdatePreview | null>(null);
const previewing = ref(false);
const applying = ref(false);
const progress = ref<BodyUpdateProgressEvent | null>(null);
const confirmMismatch = ref(false);
const newDisplayName = ref("");
const autoUploadCloud = ref(false);
const versionLabel = ref("");

let unlistenProgress: UnlistenFn | null = null;

const game = computed(() => vault.game);
const primaryRemote = computed(() => sync.primaryRemote);
const canCloudUpload = computed(
  () => Boolean(primaryRemote.value && settings.settings.bodyArchiveExtensionEnabled),
);
const existingCloudCount = computed(
  () => bodyStore.cardForGame(primaryRemote.value?.remoteId, game.value?.game_id)?.versionCount ?? 0,
);
const canSubmit = computed(() => {
  if (applying.value || previewing.value || !preview.value || !preview.value.canApply) {
    return false;
  }
  if (preview.value.identityWarning && !confirmMismatch.value) {
    return false;
  }
  return true;
});

watch(
  () => props.open,
  async (isOpen) => {
    if (isOpen) {
      sourcePath.value = "";
      preview.value = null;
      progress.value = null;
      confirmMismatch.value = false;
      newDisplayName.value = game.value?.display_name ?? "";
      autoUploadCloud.value = false;
      versionLabel.value = "";
      if (!unlistenProgress) {
        unlistenProgress = await onAppEvent(APP_EVENTS.BODY_UPDATE_PROGRESS, (ev) => {
          if (ev.gameId === game.value?.game_id) {
            progress.value = ev;
          }
        });
      }
    } else if (unlistenProgress) {
      unlistenProgress();
      unlistenProgress = null;
    }
  },
);

onUnmounted(() => {
  if (unlistenProgress) {
    unlistenProgress();
    unlistenProgress = null;
  }
});

async function runPreview(modeOverride: BodyUpdateMode | null = null) {
  if (!game.value || !sourcePath.value.trim()) return;
  previewing.value = true;
  confirmMismatch.value = false;
  try {
    preview.value = await libraryPreviewBodyUpdate(
      game.value.game_id,
      sourcePath.value.trim(),
      modeOverride,
    );
  } catch (err) {
    preview.value = null;
    toast.push(`预检失败：${extractErrorMessage(err)}`, "error");
  } finally {
    previewing.value = false;
  }
}

async function pickFolder() {
  const picked = await openDialog({
    directory: true,
    multiple: false,
    title: "选择新版游戏目录或补丁文件夹",
  });
  if (typeof picked === "string" && picked) {
    sourcePath.value = picked;
    await runPreview(null);
  }
}

async function pickExe() {
  const picked = await openDialog({
    directory: false,
    multiple: false,
    title: "选择新版游戏 .exe 启动程序",
    filters: [{ name: "Executable", extensions: ["exe"] }],
  });
  if (typeof picked === "string" && picked) {
    sourcePath.value = picked;
    await runPreview("full_replace");
  }
}

async function handleApply() {
  if (!game.value || !preview.value || !canSubmit.value) return;
  const gameId = game.value.game_id;
  const wantUpload = autoUploadCloud.value && canCloudUpload.value;
  const remoteId = primaryRemote.value?.remoteId ?? null;
  const label = versionLabel.value.trim() || null;
  const prevCloudCount = existingCloudCount.value;
  const trimmedName = newDisplayName.value.trim();

  applying.value = true;
  progress.value = {
    gameId,
    phase: "protecting",
    stage: "正在准备安全更新...",
    doneFiles: 0,
    totalFiles: preview.value.sourceFileCount,
    doneBytes: 0,
    totalBytes: preview.value.sourceTotalBytes,
    percent: 3,
  };
  try {
    const rep = await libraryApplyBodyUpdate(gameId, {
      sourcePath: sourcePath.value.trim(),
      mode: preview.value.selectedMode,
      newDisplayName:
        trimmedName && trimmedName !== game.value.display_name ? trimmedName : null,
      confirmIdentityMismatch: confirmMismatch.value,
    });

    await Promise.all([library.loadGames(), vault.loadWorkbench(gameId)]);
    const modeText =
      rep.mode === "overlay_patch"
        ? `补丁已应用（覆盖 ${rep.overwrittenFiles} / 新增 ${rep.addedFiles} 文件）`
        : `完整本体已替换（${rep.copiedFiles} 文件，${formatBytes(rep.totalBytesWritten)}）`;
    const restoreHint = rep.savesRestored ? "，受保护存档已自动回填" : "";
    toast.push(`${modeText}${restoreHint}（原目录已保留）`, "success", 5500);

    emit("update:open", false);

    if (wantUpload && remoteId) {
      emit("updated-open-env");
      void bodyExtPackageGame(remoteId, gameId, label)
        .then(async (manifest) => {
          const tag = manifest.version_label ? ` [${manifest.version_label}]` : "";
          const oldHint =
            prevCloudCount > 0
              ? `；云端留有 ${prevCloudCount} 个旧版，可在下方按需清理释放空间`
              : "";
          toast.push(
            `新版纯净本体${tag}已上传云端（${formatBytes(manifest.archive_bytes)}）${oldHint}`,
            "success",
            6500,
          );
          await bodyStore.loadStore(remoteId, { forceRefresh: false }).catch(() => {});
        })
        .catch((err) => {
          toast.push(`自动上传新版云端本体失败：${extractErrorMessage(err)}`, "error", 6500);
        });
    }
  } catch (err) {
    toast.push(`更新本地本体失败：${extractErrorMessage(err)}`, "error", 6500);
  } finally {
    applying.value = false;
  }
}
</script>

<template>
  <DialogRoot :open="props.open" @update:open="emit('update:open', $event)">
    <DialogPortal>
      <DialogOverlay class="fixed inset-0 z-40 bg-black/70 backdrop-blur-xs" />
      <DialogContent
        data-testid="update-body-dialog"
        class="fixed left-1/2 top-1/2 z-50 flex max-h-[88vh] w-full max-w-2xl -translate-x-1/2 -translate-y-1/2 flex-col overflow-hidden rounded-xl border border-slate-700 bg-surface shadow-2xl"
      >
        <div class="flex items-start justify-between border-b border-slate-800 px-5 py-4">
          <div>
            <DialogTitle class="flex items-center gap-2 text-base font-semibold text-white">
              <FolderSync :size="17" class="text-brand" />
              更新本地游戏本体 / 打补丁
            </DialogTitle>
            <DialogDescription class="mt-0.5 text-xs text-slate-400">
              自动留存更新前安全快照并保留受保护存档与自定义规则；您下载的原始文件夹将完整保留不动。
            </DialogDescription>
          </div>
          <DialogClose
            :disabled="applying"
            class="rounded-md p-1 text-slate-400 hover:bg-elevated hover:text-white disabled:opacity-40 cursor-pointer"
          >
            <X :size="16" />
          </DialogClose>
        </div>

        <div class="flex-1 space-y-4 overflow-y-auto px-5 py-4 text-xs">
          <!-- 1. 源目录 / .exe 选择 -->
          <div class="space-y-2">
            <div class="flex flex-wrap items-center justify-between gap-2">
              <span class="font-medium text-slate-200">新版游戏目录或补丁文件夹</span>
              <div class="flex items-center gap-1.5">
                <button
                  type="button"
                  :disabled="applying"
                  data-testid="update-pick-folder-btn"
                  class="inline-flex items-center gap-1 rounded-md border border-slate-700 bg-canvas px-2.5 py-1 text-[11px] text-slate-200 hover:bg-elevated cursor-pointer"
                  @click="pickFolder"
                >
                  <FolderOpen :size="12" />
                  选择文件夹
                </button>
                <button
                  type="button"
                  :disabled="applying"
                  data-testid="update-pick-exe-btn"
                  class="inline-flex items-center gap-1 rounded-md border border-slate-700 bg-canvas px-2.5 py-1 text-[11px] text-slate-200 hover:bg-elevated cursor-pointer"
                  @click="pickExe"
                >
                  <FileCode2 :size="12" />
                  选择 .exe
                </button>
              </div>
            </div>
            <div class="flex gap-2">
              <input
                v-model="sourcePath"
                data-testid="update-source-path-input"
                type="text"
                :disabled="applying"
                placeholder="粘贴或选择新版游戏目录 / 补丁目录 / 新版 .exe 路径..."
                class="min-w-0 flex-1 rounded-lg border border-slate-700 bg-canvas px-3 py-2 font-mono text-xs text-white placeholder:text-slate-500 focus:border-brand focus:outline-none"
                @keyup.enter="runPreview(null)"
              />
              <button
                type="button"
                data-testid="update-preview-btn"
                :disabled="previewing || applying || !sourcePath.trim()"
                class="inline-flex items-center gap-1.5 rounded-lg bg-brand px-3.5 py-2 text-xs font-semibold text-white hover:bg-blue-500 disabled:opacity-45 cursor-pointer"
                @click="runPreview(null)"
              >
                <Loader2 v-if="previewing" :size="13" class="animate-spin" />
                <Search v-else :size="13" />
                预检
              </button>
            </div>
          </div>

          <!-- 2. 预检面板（含改名与云端版本标签联动） -->
          <UpdateBodyPreviewPanel
            v-if="preview"
            :preview="preview"
            :confirm-mismatch="confirmMismatch"
            :applying="applying"
            :new-display-name="newDisplayName"
            :can-cloud-upload="canCloudUpload"
            :auto-upload-cloud="autoUploadCloud"
            :version-label="versionLabel"
            :existing-cloud-count="existingCloudCount"
            @select-mode="runPreview($event)"
            @update:confirm-mismatch="confirmMismatch = $event"
            @update:new-display-name="newDisplayName = $event"
            @update:auto-upload-cloud="autoUploadCloud = $event"
            @update:version-label="versionLabel = $event"
          />

          <!-- 3. 执行进度 -->
          <div
            v-if="applying && progress"
            data-testid="update-body-progress"
            class="space-y-1.5 rounded-lg border border-brand/30 bg-brand/5 p-3"
          >
            <div class="flex items-center justify-between text-xs text-blue-200">
              <span class="flex items-center gap-1.5">
                <Loader2 :size="13" class="animate-spin text-brand" />
                {{ progress.stage }}
              </span>
              <span class="font-mono">{{ progress.percent }}%</span>
            </div>
            <div class="h-1.5 w-full overflow-hidden rounded-full bg-slate-800">
              <div
                class="h-full rounded-full bg-brand transition-all duration-150"
                :style="{ width: `${progress.percent}%` }"
              />
            </div>
          </div>
        </div>

        <div class="flex items-center justify-end gap-2 border-t border-slate-800 px-5 py-3.5">
          <DialogClose
            :disabled="applying"
            class="rounded-lg border border-slate-700 px-3.5 py-1.5 text-xs text-slate-300 hover:bg-elevated disabled:opacity-40 cursor-pointer"
          >
            取消
          </DialogClose>
          <button
            type="button"
            data-testid="update-apply-btn"
            :disabled="!canSubmit"
            class="inline-flex items-center gap-1.5 rounded-lg bg-brand px-4 py-1.5 text-xs font-semibold text-white hover:bg-blue-500 disabled:opacity-45 cursor-pointer"
            @click="handleApply"
          >
            <Loader2 v-if="applying" :size="13" class="animate-spin" />
            <FolderSync v-else :size="13" />
            {{
              applying
                ? "正在安全更新..."
                : preview?.selectedMode === "overlay_patch"
                  ? "确认应用补丁"
                  : "确认替换并更新本体"
            }}
          </button>
        </div>
      </DialogContent>
    </DialogPortal>
  </DialogRoot>
</template>
