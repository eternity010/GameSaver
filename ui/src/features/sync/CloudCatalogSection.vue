<script setup lang="ts">
import {
  CheckCircle2,
  CloudDownload,
  CloudUpload,
  FolderArchive,
  Globe2,
  HardDrive,
  Loader2,
  SlidersHorizontal,
} from "lucide-vue-next";
import { computed, ref, watch } from "vue";
import { useBodyStore } from "../../stores/bodyStore";
import { useLibraryStore } from "../../stores/library";
import { useSyncStore } from "../../stores/sync";
import { useToastStore } from "../../stores/toast";
import { extractErrorMessage, formatBytes } from "../../utils/format";
import CloudStorageDrawer from "./CloudStorageDrawer.vue";

const bodyStore = useBodyStore();
const library = useLibraryStore();
const sync = useSyncStore();
const toast = useToastStore();

const drawerOpen = ref(false);
const drawerInitialTab = ref<"bodies" | "rules">("bodies");

const remote = computed(() => sync.primaryRemote);
const bodyCards = computed(() => bodyStore.cardsForRemote(remote.value?.remoteId));
const totalCloudBytes = computed(() => bodyStore.totalCloudBytes(remote.value?.remoteId));
const lastHydrate = computed(() =>
  remote.value ? bodyStore.lastHydrateByRemote[remote.value.remoteId] ?? null : null,
);
const hydrating = computed(() => bodyStore.isHydrating(remote.value?.remoteId));
const unmatchedCatalogCount = computed(
  () => sync.remoteCatalog.filter((i) => !i.localMatchedGameId).length,
);

watch(
  () => remote.value?.remoteId,
  (rid) => {
    drawerOpen.value = false;
    if (rid) void bodyStore.hydrateFromDiskCache(rid);
  },
  { immediate: true },
);

async function handleHydrateCloudLibrary() {
  const target = remote.value;
  if (!target) return;
  try {
    const [rep] = await Promise.all([
      bodyStore.hydrateCloudLibrary(target.remoteId, { forceRefreshBodies: true }),
      sync.loadRemoteCatalog(target.remoteId).catch(() => []),
    ]);
    await library.loadGames();
    const parts: string[] = [];
    if (rep.newlyRegistered > 0) parts.push(`新加入「未安装」${rep.newlyRegistered} 款`);
    if (rep.steamAutoMatched > 0) parts.push(`自动匹配本机 Steam ${rep.steamAutoMatched} 款`);
    if (rep.rulesImported > 0) parts.push(`导入云端规则 ${rep.rulesImported} 条`);
    toast.push(
      `已与「${target.name}」同步全库（云端共 ${rep.totalCloudGames} 款${parts.length ? ` · ${parts.join("，")}` : "，已全部对齐"}）`,
      "success",
      5000,
    );
  } catch (err) {
    toast.push(`同步云端游戏库失败：${extractErrorMessage(err)}`, "error", 5000);
  }
}

async function handlePublish() {
  const target = remote.value;
  if (!target) return;
  try {
    const res = await sync.publishCatalog(target.remoteId);
    await sync.loadRemoteCatalog(target.remoteId);
    toast.push(
      `已将本机 ${res.publishedGames} 款游戏的目录与已识别存档规则上传至「${target.name}」`,
      "success",
      4500,
    );
  } catch (err) {
    toast.push(`上传本机目录失败：${extractErrorMessage(err)}`, "error", 5000);
  }
}

async function openDrawer(tab: "bodies" | "rules") {
  const target = remote.value;
  drawerInitialTab.value = tab;
  drawerOpen.value = true;
  if (!target) return;
  if (tab === "rules" && !sync.remoteCatalog.length) {
    void sync.loadRemoteCatalog(target.remoteId).catch(() => {});
  } else if (tab === "bodies" && !bodyCards.value.length) {
    void bodyStore.loadStore(target.remoteId, { forceRefresh: false }).catch(() => {});
  }
}
</script>

<template>
  <div
    v-if="remote"
    data-testid="cloud-catalog-section"
    class="rounded-xl border border-slate-800 bg-surface p-5 text-xs"
  >
    <div class="flex flex-wrap items-start justify-between gap-3">
      <div class="min-w-0 flex-1">
        <h2 class="flex items-center gap-1.5 text-sm font-semibold text-white">
          <Globe2 :size="15" class="text-live" />
          云端游戏库与存储同步
        </h2>
        <p class="mt-1 text-xs text-slate-400">
          登录云端后自动将全部云端游戏（含单机本体、封面与存档规则）同步到「游戏库 → 未安装」，点进任意游戏即可原地一键安装。
        </p>
      </div>

      <div class="flex shrink-0 flex-wrap items-center gap-2">
        <button
          type="button"
          :disabled="sync.catalogPublishing || hydrating"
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
          :disabled="hydrating || sync.catalogPublishing"
          data-testid="hydrate-cloud-library-btn"
          class="inline-flex items-center gap-1.5 rounded-lg bg-brand px-3.5 py-1.5 text-xs font-semibold text-white hover:bg-blue-500 disabled:opacity-45 cursor-pointer"
          @click="handleHydrateCloudLibrary"
        >
          <Loader2 v-if="hydrating" :size="13" class="animate-spin" />
          <CloudDownload v-else :size="13" />
          {{ hydrating ? "正在同步全库..." : "一键同步云端库到本机" }}
        </button>
      </div>
    </div>

    <!-- 紧凑摘要统计条（彻底取代旧版占满整屏的长列表） -->
    <div
      data-testid="cloud-library-summary"
      class="mt-4 grid grid-cols-1 gap-2.5 sm:grid-cols-3"
    >
      <div class="flex items-center justify-between rounded-lg border border-slate-800 bg-canvas px-3.5 py-2.5">
        <div class="flex items-center gap-2 text-slate-400">
          <FolderArchive :size="14" class="text-live" />
          <span>云端本体包</span>
        </div>
        <div class="text-right">
          <span class="font-semibold text-white">{{ bodyCards.length }} 款</span>
          <span v-if="totalCloudBytes > 0" class="ml-1.5 font-mono text-[11px] text-slate-400">
            {{ formatBytes(totalCloudBytes) }}
          </span>
        </div>
      </div>

      <div class="flex items-center justify-between rounded-lg border border-slate-800 bg-canvas px-3.5 py-2.5">
        <div class="flex items-center gap-2 text-slate-400">
          <HardDrive :size="14" class="text-guard" />
          <span>本机游戏库</span>
        </div>
        <div class="text-right text-[11px] text-slate-300">
          <strong class="text-white">{{ library.playableCount }}</strong> 可启动 ·
          <strong class="text-slate-200">{{ library.uninstalledCount }}</strong> 未安装
        </div>
      </div>

      <div class="flex items-center justify-between rounded-lg border border-slate-800 bg-canvas px-3.5 py-2.5">
        <div class="flex items-center gap-2 text-slate-400">
          <CheckCircle2 :size="14" class="text-brand" />
          <span>跨机对齐状态</span>
        </div>
        <div class="text-right text-[11px]">
          <span v-if="unmatchedCatalogCount > 0" class="font-medium text-amber-300">
            {{ unmatchedCatalogCount }} 款待绑定
          </span>
          <span v-else-if="lastHydrate" class="text-guard">
            已同步 ({{ lastHydrate.totalCloudGames }} 款)
          </span>
          <span v-else class="text-slate-400">就绪</span>
        </div>
      </div>
    </div>

    <div class="mt-3 flex flex-wrap items-center justify-end gap-2">
      <button
        type="button"
        data-testid="open-cloud-bodies-drawer-btn"
        class="inline-flex items-center gap-1.5 rounded-md border border-slate-700/80 bg-canvas px-2.5 py-1 text-[11px] text-slate-300 hover:bg-elevated hover:text-white cursor-pointer"
        @click="openDrawer('bodies')"
      >
        <FolderArchive :size="12" class="text-live" />
        管理云端本体空间 ({{ bodyCards.length }})
      </button>
      <button
        type="button"
        data-testid="open-cloud-rules-drawer-btn"
        class="inline-flex items-center gap-1.5 rounded-md border border-slate-700/80 bg-canvas px-2.5 py-1 text-[11px] text-slate-300 hover:bg-elevated hover:text-white cursor-pointer"
        @click="openDrawer('rules')"
      >
        <SlidersHorizontal :size="12" class="text-slate-400" />
        高级：查看跨机规则明细
      </button>
    </div>

    <CloudStorageDrawer
      v-if="remote"
      v-model:open="drawerOpen"
      :remote-id="remote.remoteId"
      :initial-tab="drawerInitialTab"
    />
  </div>
</template>
