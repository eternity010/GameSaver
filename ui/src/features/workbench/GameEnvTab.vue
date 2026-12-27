<script setup lang="ts">
import {
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogOverlay,
  AlertDialogPortal,
  AlertDialogRoot,
  AlertDialogTitle,
} from "reka-ui";
import {
  CloudDownload,
  FolderInput,
  FolderOpen,
  FolderSync,
  HardDrive,
  Pencil,
  Save,
  Trash2,
} from "lucide-vue-next";
import { computed, ref, watch } from "vue";
import { useInPlaceInstall } from "../../composables/useInPlaceInstall";
import { useLibraryStore } from "../../stores/library";
import { useSettingsStore } from "../../stores/settings";
import { useToastStore } from "../../stores/toast";
import { useVaultStore } from "../../stores/vault";
import { extractErrorMessage, formatBytes } from "../../utils/format";
import GameCloudBodySection from "./GameCloudBodySection.vue";

const emit = defineEmits<{
  (e: "open-update-body"): void;
  (e: "open-install-dir"): void;
}>();

const library = useLibraryStore();
const vault = useVaultStore();
const settings = useSettingsStore();
const toast = useToastStore();
const { installing, installCloudBody } = useInPlaceInstall();

const newDisplayName = ref("");
const savingName = ref(false);
const newInstallRoot = ref("");
const savingRoot = ref(false);
const migrating = ref(false);
const uninstalling = ref(false);
const uninstallConfirmOpen = ref(false);

const isOfficialPlatform = computed(() =>
  ["steam", "epic", "gog"].includes(vault.game?.platform_source ?? ""),
);
const isManagedBody = computed(() => vault.game?.platform_source === "managed_body");
const isLocalStandalone = computed(() => vault.game?.platform_source === "local");

const storageModeLabel = computed(() => {
  if (isManagedBody.value) return "统一单机托管库（副本集中管理）";
  if (isOfficialPlatform.value) return "官方平台原地零拷贝（不搬运本体）";
  return "本地原地索引（未纳入统一单机库）";
});

watch(
  () => [vault.game?.install_root, vault.game?.display_name] as const,
  ([root, name]) => {
    newInstallRoot.value = root ?? "";
    newDisplayName.value = name ?? "";
  },
  { immediate: true },
);

async function handleRenameGame() {
  if (!vault.game || !newDisplayName.value.trim()) return;
  const gameId = vault.game.game_id;
  savingName.value = true;
  try {
    await library.renameGame(gameId, newDisplayName.value.trim());
    if (vault.loadedGameId === gameId) await vault.loadWorkbench(gameId);
    toast.push("游戏显示名称已更新（Game ID 与所有快照不受影响）", "success");
  } catch (err) {
    toast.push(`重命名失败：${extractErrorMessage(err)}`, "error");
  } finally {
    savingName.value = false;
  }
}

async function handleRebindRoot() {
  if (!vault.game || !newInstallRoot.value.trim()) return;
  const gameId = vault.game.game_id;
  savingRoot.value = true;
  try {
    await library.rebindInstallRoot(gameId, newInstallRoot.value.trim());
    if (vault.loadedGameId === gameId) await vault.loadWorkbench(gameId);
    toast.push("安装目录已重新绑定（历史快照与分支完全保留）", "success");
  } catch (err) {
    toast.push(`重绑失败：${extractErrorMessage(err)}`, "error");
  } finally {
    savingRoot.value = false;
  }
}

async function handleMigrateToManaged() {
  if (!vault.game) return;
  if (!settings.settings.managedLibraryRoot?.trim()) {
    toast.push("请先在「设置」中配置统一单机游戏库根目录", "warn");
    library.setView("settings");
    return;
  }
  const gameId = vault.game.game_id;
  migrating.value = true;
  try {
    const updated = await library.migrateToManaged(gameId);
    if (vault.loadedGameId === gameId) await vault.loadWorkbench(gameId);
    toast.push(`已复制本体至统一托管库：${updated.install_root}（原目录已保留）`, "success");
  } catch (err) {
    toast.push(`复制到统一托管库失败：${extractErrorMessage(err)}`, "error");
  } finally {
    migrating.value = false;
  }
}

async function handleUninstallManaged() {
  if (!vault.game) return;
  const gameId = vault.game.game_id;
  uninstalling.value = true;
  try {
    const rep = await library.uninstallManagedBody(gameId);
    uninstallConfirmOpen.value = false;
    if (vault.loadedGameId === gameId) await vault.loadWorkbench(gameId);
    const snapHint = rep.safetySnapshotId ? "，并已先留存卸载前安全快照" : "";
    toast.push(`已卸载本地托管本体，释放 ${formatBytes(rep.reclaimedBytes)}${snapHint}`, "success");
  } catch (err) {
    toast.push(`卸载本地本体失败：${extractErrorMessage(err)}`, "error");
  } finally {
    uninstalling.value = false;
  }
}
</script>

<template>
  <div v-if="vault.game" class="space-y-4">
    <!-- 统一单机托管库与双轨存储模式 -->
    <div class="rounded-xl border border-slate-800 bg-surface p-5">
      <div class="flex flex-wrap items-start justify-between gap-3">
        <div>
          <h3 class="flex items-center gap-1.5 text-sm font-semibold text-white">
            <HardDrive :size="15" class="text-live" />
            本体存储模式
          </h3>
          <div class="mt-1.5 flex flex-wrap items-center gap-2 text-xs">
            <span
              data-testid="storage-mode-badge"
              :class="[
                'rounded-full px-2.5 py-0.5 font-medium',
                isManagedBody
                  ? 'bg-guard/15 text-guard'
                  : isOfficialPlatform
                    ? 'bg-brand/15 text-brand'
                    : 'bg-slate-800 text-slate-300',
              ]"
            >
              {{ storageModeLabel }}
            </span>
            <span class="font-mono text-[11px] text-slate-500">
              {{ vault.game.install_root || "未绑定本地路径（云端归档）" }}
            </span>
          </div>
        </div>

        <div class="flex flex-wrap items-center gap-2">
          <button
            v-if="vault.localBodyPresent"
            type="button"
            data-testid="env-open-install-dir-btn"
            class="inline-flex items-center gap-1.5 rounded-lg border border-slate-700 bg-canvas px-3 py-2 text-xs font-medium text-slate-200 hover:bg-elevated cursor-pointer"
            @click="emit('open-install-dir')"
          >
            <FolderOpen :size="13" />
            打开游戏目录
          </button>

          <button
            v-if="isLocalStandalone && vault.localBodyPresent"
            type="button"
            data-testid="migrate-to-managed-btn"
            :disabled="migrating"
            class="inline-flex items-center gap-1.5 rounded-lg bg-brand px-3.5 py-2 text-xs font-semibold text-white hover:bg-blue-500 disabled:opacity-50 cursor-pointer"
            @click="handleMigrateToManaged"
          >
            <FolderInput :size="13" />
            {{ migrating ? "正在复制本体..." : "复制到统一托管库（保留原目录）" }}
          </button>

          <button
            v-if="!isOfficialPlatform"
            type="button"
            data-testid="open-update-body-btn"
            class="inline-flex items-center gap-1.5 rounded-lg border border-brand/50 bg-brand/15 px-3.5 py-2 text-xs font-semibold text-blue-200 hover:bg-brand/25 cursor-pointer"
            @click="emit('open-update-body')"
          >
            <FolderSync :size="13" />
            更新本体 / 打补丁
          </button>

          <button
            v-if="isManagedBody && vault.localBodyPresent"
            type="button"
            data-testid="uninstall-managed-btn"
            :disabled="uninstalling"
            class="inline-flex items-center gap-1.5 rounded-lg border border-rose-500/40 bg-rose-500/10 px-3.5 py-2 text-xs font-semibold text-rose-300 hover:bg-rose-500/20 disabled:opacity-50 cursor-pointer"
            @click="uninstallConfirmOpen = true"
          >
            <Trash2 :size="13" />
            卸载本地本体释放空间
          </button>
          <button
            v-else-if="isManagedBody && !vault.localBodyPresent"
            type="button"
            :disabled="installing"
            data-testid="env-reinstall-body-btn"
            class="inline-flex items-center gap-1.5 rounded-lg bg-brand px-3.5 py-2 text-xs font-semibold text-white hover:bg-blue-500 disabled:opacity-50 cursor-pointer"
            @click="installCloudBody(vault.game.game_id)"
          >
            <CloudDownload :size="13" />
            {{ installing ? "正在下载安装..." : "原地一键下载安装" }}
          </button>
        </div>
      </div>

      <div class="mt-4 flex flex-wrap items-center gap-2 border-t border-slate-800/80 pt-4">
        <span class="flex items-center gap-1 text-xs text-slate-400">
          <Pencil :size="12" />
          游戏名称
        </span>
        <input
          v-model="newDisplayName"
          data-testid="rename-game-input"
          type="text"
          class="min-w-48 flex-1 rounded-lg border border-slate-700 bg-canvas px-3 py-1.5 text-xs text-white focus:border-brand focus:outline-none"
          @keyup.enter="handleRenameGame"
        />
        <span class="font-mono text-[11px] text-slate-500">ID: {{ vault.game.game_id }}</span>
        <button
          type="button"
          data-testid="rename-game-btn"
          :disabled="savingName"
          class="rounded-lg border border-slate-700 bg-elevated px-3 py-1.5 text-xs font-medium text-slate-200 hover:bg-slate-700 disabled:opacity-50 cursor-pointer"
          @click="handleRenameGame"
        >
          {{ savingName ? "保存中..." : "保存名称" }}
        </button>
      </div>
    </div>

    <!-- 原地路径管理与目录重绑 -->
    <div class="rounded-xl border border-slate-800 bg-surface p-5">
      <h3 class="flex items-center gap-1.5 text-sm font-semibold text-white">
        <FolderSync :size="15" class="text-brand" />
        路径管理与安装目录重绑
      </h3>
      <p class="mt-1 text-xs text-slate-400">
        游戏在磁盘中被移动或更换盘符后，更新此处路径即可无缝续接所有历史快照与周目分支。
      </p>

      <div class="mt-4 flex flex-wrap gap-2">
        <input
          v-model="newInstallRoot"
          type="text"
          class="min-w-72 flex-1 rounded-lg border border-slate-700 bg-canvas px-3 py-2 font-mono text-xs text-white focus:border-brand focus:outline-none"
        />
        <button
          type="button"
          :disabled="savingRoot"
          class="flex items-center gap-1.5 rounded-lg bg-brand px-4 py-2 text-xs font-semibold text-white hover:bg-blue-500 disabled:opacity-50 cursor-pointer"
          @click="handleRebindRoot"
        >
          <Save :size="14" />
          保存新路径
        </button>
      </div>
    </div>

    <!-- 单游戏云端纯净本体与版本管理 -->
    <GameCloudBodySection />

    <!-- 卸载本地托管本体确认框 -->
    <AlertDialogRoot v-model:open="uninstallConfirmOpen">
      <AlertDialogPortal>
        <AlertDialogOverlay class="fixed inset-0 z-40 bg-black/70 backdrop-blur-xs" />
        <AlertDialogContent
          data-testid="uninstall-managed-confirm-dialog"
          class="fixed left-1/2 top-1/2 z-50 w-full max-w-md -translate-x-1/2 -translate-y-1/2 rounded-xl border border-slate-700 bg-surface p-5 shadow-2xl"
        >
          <AlertDialogTitle class="text-base font-semibold text-white">
            确认卸载本地托管本体？
          </AlertDialogTitle>
          <AlertDialogDescription class="mt-2 space-y-2 text-xs leading-relaxed text-slate-300">
            <p>
              仅删除统一托管库内的游戏本体副本：
              <code class="font-mono text-rose-300">{{ vault.game.install_root }}</code>
            </p>
            <p class="text-slate-400">
              历史存档快照、云端存档与云端本体包均完整保留；若工作区有未提交存档，系统将先自动创建一份安全快照。
            </p>
          </AlertDialogDescription>
          <div class="mt-5 flex justify-end gap-2">
            <AlertDialogCancel
              class="rounded-lg border border-slate-700 px-3.5 py-1.5 text-xs text-slate-300 hover:bg-elevated cursor-pointer"
            >
              取消
            </AlertDialogCancel>
            <AlertDialogAction
              data-testid="confirm-uninstall-managed-btn"
              :disabled="uninstalling"
              class="rounded-lg bg-rose-600 px-4 py-1.5 text-xs font-semibold text-white hover:bg-rose-500 disabled:opacity-50 cursor-pointer"
              @click.prevent="handleUninstallManaged"
            >
              {{ uninstalling ? "正在安全卸载..." : "确认卸载释放空间" }}
            </AlertDialogAction>
          </div>
        </AlertDialogContent>
      </AlertDialogPortal>
    </AlertDialogRoot>
  </div>
</template>
