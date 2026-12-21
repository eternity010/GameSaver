<script setup lang="ts">
import { open } from "@tauri-apps/plugin-dialog";
import {
  ArrowRight,
  CheckCircle2,
  CloudDownload,
  CloudUpload,
  FileCode,
  FolderOpen,
  Globe2,
  Loader2,
  ShieldCheck,
} from "lucide-vue-next";
import { computed, ref, watch } from "vue";
import type { RemoteCatalogItemView } from "../../api/types";
import { useLibraryStore } from "../../stores/library";
import { useSyncStore } from "../../stores/sync";
import { useToastStore } from "../../stores/toast";
import { extractErrorMessage, formatUnixTime } from "../../utils/format";

const library = useLibraryStore();
const sync = useSyncStore();
const toast = useToastStore();

const bindingGameId = ref<string | null>(null);
const loadedOnce = ref(false);

const remote = computed(() => sync.primaryRemote);

watch(
  () => remote.value?.remoteId,
  () => {
    loadedOnce.value = false;
    bindingGameId.value = null;
  },
);

async function handlePublish() {
  const target = remote.value;
  if (!target) return;
  try {
    const res = await sync.publishCatalog(target.remoteId);
    toast.push(
      `已将本机 ${res.publishedGames} 款游戏的目录与已识别存档规则上传至「${target.name}」`,
      "success",
      4500,
    );
    if (remote.value?.remoteId === target.remoteId) {
      await sync.loadRemoteCatalog(target.remoteId);
      if (remote.value?.remoteId === target.remoteId) loadedOnce.value = true;
    }
  } catch (err) {
    toast.push(`上传平台目录失败：${extractErrorMessage(err)}`, "error", 5000);
  }
}

async function handleLoad() {
  const target = remote.value;
  if (!target) return;
  try {
    const list = await sync.loadRemoteCatalog(target.remoteId);
    if (remote.value?.remoteId !== target.remoteId) return;
    loadedOnce.value = true;
    if (!list.length) {
      toast.push("云端尚无跨机游戏目录，可在主力机先点击「上传本机目录与规则」", "info");
    } else {
      toast.push(`已从「${target.name}」读取 ${list.length} 款云端游戏与规则`, "success");
    }
  } catch (err) {
    if (remote.value?.remoteId === target.remoteId) {
      toast.push(`拉取云端目录失败：${extractErrorMessage(err)}`, "error", 5000);
    }
  }
}

async function bindWithTarget(item: RemoteCatalogItemView, localTargetPath: string | null) {
  const target = remote.value;
  if (!target) return;
  bindingGameId.value = item.gameId;
  try {
    const rep = await sync.bindRemoteGame(target.remoteId, item.gameId, {
      localTargetPath,
      applyRule: true,
      restoreSaves: true,
    });
    await library.loadGames();
    const parts: string[] = [];
    if (rep.registeredNew) parts.push("已绑定并注册到本机");
    if (rep.ruleApplied) parts.push("已导入云端存档规则");
    if (rep.savesRestored) parts.push("已恢复最新云端存档");
    toast.push(
      `${item.displayName}：${parts.length ? parts.join("，") : "已同步最新状态"}`,
      "success",
      5000,
    );
  } catch (err) {
    toast.push(`跨机导入失败：${extractErrorMessage(err)}`, "error", 5000);
  } finally {
    bindingGameId.value = null;
  }
}

async function handlePickExe(item: RemoteCatalogItemView) {
  try {
    const picked = await open({
      directory: false,
      multiple: false,
      title: `为「${item.displayName}」选择本机启动程序 (.exe)`,
      filters: [{ name: "游戏可执行文件", extensions: ["exe"] }],
    });
    if (typeof picked === "string" && picked) {
      await bindWithTarget(item, picked);
    }
  } catch (err) {
    toast.push(`选择文件失败：${extractErrorMessage(err)}`, "error");
  }
}

async function handlePickDir(item: RemoteCatalogItemView) {
  try {
    const picked = await open({
      directory: true,
      multiple: false,
      title: `为「${item.displayName}」选择本机安装目录`,
    });
    if (typeof picked === "string" && picked) {
      await bindWithTarget(item, picked);
    }
  } catch (err) {
    toast.push(`选择目录失败：${extractErrorMessage(err)}`, "error");
  }
}

function openLocalWorkbench(gameId: string) {
  library.selectGame(gameId);
}
</script>

<template>
  <div
    v-if="remote"
    data-testid="cloud-catalog-section"
    class="rounded-xl border border-slate-800 bg-surface p-5 text-xs"
  >
    <div class="flex flex-wrap items-start justify-between gap-3">
      <div>
        <h2 class="flex items-center gap-1.5 text-sm font-semibold text-white">
          <Globe2 :size="15" class="text-live" />
          跨机游戏目录与已识别存档规则同步
        </h2>
        <p class="mt-1 text-xs text-slate-400">
          同步各设备的游戏清单与跨机可移植规则（含冷门游戏学习或手配的存档路径）。在新电脑上拉取后绑定本机目录即可直接复用规则与存档，无需重复识别。
        </p>
      </div>

      <div class="flex shrink-0 flex-wrap items-center gap-2">
        <button
          type="button"
          :disabled="sync.catalogPublishing || sync.catalogLoading"
          data-testid="publish-catalog-btn"
          class="inline-flex items-center gap-1.5 rounded-lg border border-slate-700 bg-canvas px-3 py-1.5 text-xs text-slate-200 hover:bg-elevated disabled:opacity-45 cursor-pointer"
          @click="handlePublish"
        >
          <Loader2 v-if="sync.catalogPublishing" :size="13" class="animate-spin" />
          <CloudUpload v-else :size="13" class="text-live" />
          {{ sync.catalogPublishing ? "上传中..." : "上传本机目录与规则" }}
        </button>

        <button
          type="button"
          :disabled="sync.catalogLoading || sync.catalogPublishing"
          data-testid="load-remote-catalog-btn"
          class="inline-flex items-center gap-1.5 rounded-lg bg-brand px-3.5 py-1.5 text-xs font-semibold text-white hover:bg-blue-500 disabled:opacity-45 cursor-pointer"
          @click="handleLoad"
        >
          <Loader2 v-if="sync.catalogLoading" :size="13" class="animate-spin" />
          <CloudDownload v-else :size="13" />
          {{ sync.catalogLoading ? "拉取中..." : "拉取云端游戏目录" }}
        </button>
      </div>
    </div>

    <div
      v-if="sync.remoteCatalog.length"
      class="mt-4 space-y-2"
    >
      <div
        v-for="item in sync.remoteCatalog"
        :key="item.gameId"
        :data-testid="`remote-catalog-item-${item.gameId}`"
        class="flex flex-wrap items-center justify-between gap-3 rounded-lg border border-slate-800 bg-canvas px-3.5 py-3"
      >
        <div class="min-w-0 flex-1 space-y-1">
          <div class="flex flex-wrap items-center gap-2">
            <span class="font-semibold text-white">{{ item.displayName }}</span>
            <span class="rounded bg-elevated px-1.5 py-0.5 font-mono text-[10px] text-slate-400">
              {{ item.gameId }}
            </span>
            <span
              v-if="item.hasRule"
              class="inline-flex items-center gap-1 rounded-full bg-guard/15 px-2 py-0.5 text-[10px] font-medium text-guard"
            >
              <ShieldCheck :size="11" />
              含云端规则{{ item.ruleSource ? ` (${item.ruleSource})` : "" }}
            </span>
            <span
              v-else
              class="rounded-full bg-elevated px-2 py-0.5 text-[10px] text-slate-400"
            >
              无规则
            </span>
            <span
              v-if="item.localMatchedGameId"
              class="inline-flex items-center gap-1 rounded-full bg-brand/15 px-2 py-0.5 text-[10px] font-medium text-blue-300"
            >
              <CheckCircle2 :size="11" />
              本机已关联
            </span>
          </div>
          <div class="text-[11px] text-slate-500">
            来源设备：{{ item.fromDeviceName }} · 分支 {{ item.activeBranch }} · 更新于
            {{ formatUnixTime(item.updatedAt) }}
          </div>
        </div>

        <div class="flex shrink-0 flex-wrap items-center gap-2">
          <template v-if="item.localMatchedGameId">
            <button
              v-if="item.hasRule"
              type="button"
              :disabled="bindingGameId === item.gameId"
              :data-testid="`apply-remote-rule-btn-${item.gameId}`"
              class="inline-flex items-center gap-1 rounded-lg border border-slate-700 bg-elevated px-2.5 py-1.5 text-[11px] text-slate-200 hover:bg-slate-700 disabled:opacity-45 cursor-pointer"
              @click="bindWithTarget(item, null)"
            >
              <Loader2 v-if="bindingGameId === item.gameId" :size="12" class="animate-spin" />
              {{ item.localHasRule ? "覆盖应用云端规则" : "一键导入云端规则" }}
            </button>
            <button
              type="button"
              class="inline-flex items-center gap-1 rounded-lg border border-slate-700 bg-surface px-2.5 py-1.5 text-[11px] text-slate-300 hover:bg-elevated cursor-pointer"
              @click="openLocalWorkbench(item.localMatchedGameId)"
            >
              打开工作台
              <ArrowRight :size="11" />
            </button>
          </template>

          <template v-else>
            <button
              type="button"
              :disabled="bindingGameId === item.gameId"
              :data-testid="`bind-exe-btn-${item.gameId}`"
              class="inline-flex items-center gap-1 rounded-lg bg-guard px-2.5 py-1.5 text-[11px] font-semibold text-slate-950 hover:bg-emerald-400 disabled:opacity-45 cursor-pointer"
              @click="handlePickExe(item)"
            >
              <Loader2 v-if="bindingGameId === item.gameId" :size="12" class="animate-spin" />
              <FileCode v-else :size="12" />
              选本机 .exe 绑定导入
            </button>
            <button
              type="button"
              :disabled="bindingGameId === item.gameId"
              :data-testid="`bind-dir-btn-${item.gameId}`"
              class="inline-flex items-center gap-1 rounded-lg border border-slate-700 bg-elevated px-2.5 py-1.5 text-[11px] text-slate-200 hover:bg-slate-700 disabled:opacity-45 cursor-pointer"
              @click="handlePickDir(item)"
            >
              <FolderOpen :size="12" class="text-amber-300" />
              选目录绑定
            </button>
          </template>
        </div>
      </div>
    </div>

    <div
      v-else-if="loadedOnce"
      class="mt-3 rounded-lg border border-dashed border-slate-800 bg-canvas px-4 py-3 text-[11px] text-slate-500"
    >
      云端「{{ remote.name }}」尚无设备目录文件（`gamesaver-v2/catalog/`）。点击「上传本机目录与规则」或执行一次存档同步后将自动生成。
    </div>
  </div>
</template>
