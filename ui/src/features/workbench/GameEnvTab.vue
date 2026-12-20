<script setup lang="ts">
import { FolderArchive, FolderSync, Save } from "lucide-vue-next";
import { ref, watch } from "vue";
import { bodyExtPackageGame } from "../../api/commands";
import { useLibraryStore } from "../../stores/library";
import { useSettingsStore } from "../../stores/settings";
import { useSyncStore } from "../../stores/sync";
import { useToastStore } from "../../stores/toast";
import { useVaultStore } from "../../stores/vault";
import { extractErrorMessage, formatBytes } from "../../utils/format";

const library = useLibraryStore();
const vault = useVaultStore();
const settings = useSettingsStore();
const sync = useSyncStore();
const toast = useToastStore();

const newInstallRoot = ref("");
const savingRoot = ref(false);
const packaging = ref(false);

watch(
  () => vault.game?.install_root,
  (val) => {
    newInstallRoot.value = val ?? "";
  },
  { immediate: true },
);

async function handleRebindRoot() {
  if (!vault.game || !newInstallRoot.value.trim()) return;
  savingRoot.value = true;
  try {
    await library.rebindInstallRoot(vault.game.game_id, newInstallRoot.value.trim());
    await vault.loadWorkbench(vault.game.game_id);
    toast.push("安装目录已重新绑定（历史快照与分支完全保留）", "success");
  } catch (err) {
    toast.push(`重绑失败：${extractErrorMessage(err)}`, "error");
  } finally {
    savingRoot.value = false;
  }
}

async function handleQuickPackageBody() {
  if (!vault.game) return;
  const remote = sync.primaryRemote;
  if (!remote) {
    toast.push("请先在「云同步」配置并解锁远端存储", "warn");
    return;
  }
  packaging.value = true;
  try {
    const manifest = await bodyExtPackageGame(remote.remoteId, vault.game.game_id);
    toast.push(
      `免安装本体已上传（${manifest.file_count} 文件，归档 ${formatBytes(manifest.archive_bytes)}，已自动排除存档目录）`,
      "success",
    );
  } catch (err) {
    toast.push(`打包上传失败：${extractErrorMessage(err)}`, "error");
  } finally {
    packaging.value = false;
  }
}
</script>

<template>
  <div v-if="vault.game" class="space-y-4">
    <div class="rounded-xl border border-slate-800 bg-surface p-5">
      <h3 class="flex items-center gap-1.5 text-sm font-semibold text-white">
        <FolderSync :size="15" class="text-brand" />
        原地路径管理与安装目录重绑
      </h3>
      <p class="mt-1 text-xs text-slate-400">
        游戏在磁盘中被移动或更换盘符后，只需更新此处路径即可无缝续接所有历史快照，绝不搬运游戏本体。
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

    <!-- 可选免安装本体云库扩展入口（默认隐藏，受 settings.bodyArchiveExtensionEnabled 控制） -->
    <div
      v-if="settings.settings.bodyArchiveExtensionEnabled"
      class="rounded-xl border border-slate-800 bg-surface p-5"
    >
      <div class="flex flex-wrap items-center justify-between gap-3">
        <div>
          <h4 class="flex items-center gap-1.5 text-sm font-semibold text-white">
            <FolderArchive :size="15" class="text-live" />
            便携版免安装本体归档扩展
          </h4>
          <p class="mt-1 text-xs text-slate-400">
            自动通过 Vault 排除所有受保护存档路径，仅将纯净游戏本体打包上传至云端。
          </p>
        </div>
        <button
          type="button"
          :disabled="packaging"
          class="rounded-lg border border-slate-700 bg-elevated px-3.5 py-2 text-xs font-semibold text-white hover:bg-slate-700 disabled:opacity-50 cursor-pointer"
          @click="handleQuickPackageBody"
        >
          {{ packaging ? "正在排除存档并打包上传..." : "上传纯净本体包" }}
        </button>
      </div>
    </div>
  </div>
</template>
