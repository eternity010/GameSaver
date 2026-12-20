<script setup lang="ts">
import { Download, FolderArchive, RefreshCw, Upload } from "lucide-vue-next";
import { ref } from "vue";
import {
  bodyExtInstall,
  bodyExtListRemote,
  bodyExtPackageGame,
} from "../../api/commands";
import type { RemoteBodyManifest } from "../../api/types";
import { useLibraryStore } from "../../stores/library";
import { useSyncStore } from "../../stores/sync";
import { useToastStore } from "../../stores/toast";
import { extractErrorMessage, formatBytes, formatUnixTime } from "../../utils/format";

const library = useLibraryStore();
const sync = useSyncStore();
const toast = useToastStore();

const selectedGameId = ref("");
const targetDir = ref("");
const versions = ref<RemoteBodyManifest[]>([]);
const loading = ref(false);
const busy = ref(false);

async function refreshVersions() {
  if (!sync.primaryRemote || !selectedGameId.value) return;
  loading.value = true;
  try {
    versions.value = await bodyExtListRemote(sync.primaryRemote.remoteId, selectedGameId.value);
  } catch (err) {
    toast.push(`查询云端本体失败：${extractErrorMessage(err)}`, "error");
  } finally {
    loading.value = false;
  }
}

async function handlePackage() {
  if (!sync.primaryRemote || !selectedGameId.value) {
    toast.push("请先选择游戏与已解锁的云端远端", "warn");
    return;
  }
  busy.value = true;
  try {
    const manifest = await bodyExtPackageGame(sync.primaryRemote.remoteId, selectedGameId.value);
    toast.push(`本体归档上传成功：版本 ${manifest.version_id}`, "success");
    await refreshVersions();
  } catch (err) {
    toast.push(`本体归档失败：${extractErrorMessage(err)}`, "error");
  } finally {
    busy.value = false;
  }
}

async function handleInstall(versionId: string) {
  if (!sync.primaryRemote || !selectedGameId.value || !targetDir.value.trim()) {
    toast.push("请先填写目标安装目录", "warn");
    return;
  }
  busy.value = true;
  try {
    const rep = await bodyExtInstall(
      sync.primaryRemote.remoteId,
      selectedGameId.value,
      versionId,
      targetDir.value.trim(),
    );
    toast.push(`已校验并安装 ${rep.extracted_files} 个本体文件至 ${rep.install_dir}`, "success");
  } catch (err) {
    toast.push(`云端安装失败：${extractErrorMessage(err)}`, "error");
  } finally {
    busy.value = false;
  }
}
</script>

<template>
  <section data-testid="body-archive-page" class="flex-1 overflow-y-auto p-6">
    <div class="mx-auto max-w-4xl space-y-5">
      <div>
        <h1 class="flex items-center gap-2 text-xl font-semibold text-white">
          <FolderArchive :size="20" class="text-live" />
          便携版免安装本体云库（可选扩展）
        </h1>
        <p class="mt-1 text-xs text-slate-400">
          与核心存档平台完全解耦：打包时自动排除受 Vault 保护的存档目录，避免新机解压覆盖真实存档。
        </p>
      </div>

      <div class="rounded-xl border border-slate-800 bg-surface p-5 text-xs space-y-4">
        <div class="flex flex-wrap items-end gap-3">
          <label class="min-w-56 flex-1 space-y-1">
            <span class="text-slate-400">选择已纳管游戏</span>
            <select
              v-model="selectedGameId"
              class="w-full rounded-lg border border-slate-700 bg-canvas px-3 py-2 text-white"
              @change="refreshVersions"
            >
              <option value="">-- 请选择游戏 --</option>
              <option v-for="g in library.games" :key="g.gameId" :value="g.gameId">
                {{ g.displayName }} ({{ g.gameId }})
              </option>
            </select>
          </label>

          <button
            type="button"
            :disabled="!selectedGameId || loading"
            class="flex items-center gap-1.5 rounded-lg border border-slate-700 bg-elevated px-3.5 py-2 text-slate-200 hover:bg-slate-700 disabled:opacity-50 cursor-pointer"
            @click="refreshVersions"
          >
            <RefreshCw :size="13" />
            刷新云端版本
          </button>

          <button
            type="button"
            :disabled="!selectedGameId || busy"
            class="flex items-center gap-1.5 rounded-lg bg-brand px-4 py-2 font-semibold text-white hover:bg-blue-500 disabled:opacity-50 cursor-pointer"
            @click="handlePackage"
          >
            <Upload :size="13" />
            打包并上传纯净本体
          </button>
        </div>

        <label class="block space-y-1">
          <span class="text-slate-400">新机安装目标目录（下载安装时必填）</span>
          <input
            v-model="targetDir"
            type="text"
            placeholder="例如：D:\Games\Installed\MyPortableGame"
            class="w-full rounded-lg border border-slate-700 bg-canvas px-3 py-2 font-mono text-white"
          />
        </label>
      </div>

      <div class="rounded-xl border border-slate-800 bg-surface p-5 text-xs">
        <h2 class="mb-3 font-semibold text-slate-200">云端可用本体版本 ({{ versions.length }})</h2>
        <div v-if="!versions.length" class="py-8 text-center text-slate-500">
          暂无云端本体记录。
        </div>
        <div v-else class="space-y-2">
          <div
            v-for="v in versions"
            :key="v.version_id"
            class="flex flex-wrap items-center justify-between gap-3 rounded-lg border border-slate-800 bg-canvas p-3"
          >
            <div>
              <div class="font-mono font-semibold text-white">{{ v.version_id }}</div>
              <div class="mt-0.5 text-[11px] text-slate-400">
                {{ v.file_count }} 文件 · 归档 {{ formatBytes(v.archive_bytes) }} · 原始
                {{ formatBytes(v.total_raw_bytes) }} · {{ formatUnixTime(v.created_at) }}
              </div>
            </div>
            <button
              type="button"
              :disabled="busy"
              class="flex items-center gap-1.5 rounded-lg bg-guard px-3.5 py-1.5 font-semibold text-slate-950 hover:bg-emerald-400 disabled:opacity-50 cursor-pointer"
              @click="handleInstall(v.version_id)"
            >
              <Download :size="13" />
              校验并安装到本地
            </button>
          </div>
        </div>
      </div>
    </div>
  </section>
</template>
