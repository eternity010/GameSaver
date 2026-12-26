<script setup lang="ts">
import {
  CheckCircle2,
  ChevronLeft,
  ChevronRight,
  CloudDownload,
  FolderArchive,
  HardDrive,
  Loader2,
  RefreshCw,
  Search,
  Upload,
} from "lucide-vue-next";
import { computed, onMounted, ref, watch } from "vue";
import { bodyExtPackageGame } from "../../api/commands";
import type { StoreBodyCardView } from "../../api/types";
import GameCoverThumb from "../../components/GameCoverThumb.vue";
import TransferProgressCard from "../../components/TransferProgressCard.vue";
import { useBodyStore } from "../../stores/bodyStore";
import { useLibraryStore } from "../../stores/library";
import { useNotificationsStore } from "../../stores/notifications";
import { useSettingsStore } from "../../stores/settings";
import { useSyncStore } from "../../stores/sync";
import { useToastStore } from "../../stores/toast";
import { extractErrorMessage, formatBytes } from "../../utils/format";
import BodyStoreDetailDialog from "./BodyStoreDetailDialog.vue";

const PAGE_SIZE = 12;

const bodyStore = useBodyStore();
const library = useLibraryStore();
const notifications = useNotificationsStore();
const settings = useSettingsStore();
const sync = useSyncStore();
const toast = useToastStore();

const uploading = ref(false);
const searchQuery = ref("");
const uploadGameId = ref("");
const activeCardId = ref<string | null>(null);
const detailOpen = ref(false);
const currentPage = ref(1);

const remoteId = computed(() => sync.primaryRemote?.remoteId ?? null);
const cards = computed(() => bodyStore.cardsForRemote(remoteId.value));
const loading = computed(() => bodyStore.isLoading(remoteId.value));
const refreshing = computed(() => bodyStore.isRefreshing(remoteId.value));

const activeCard = computed(
  () => cards.value.find((c) => c.gameId === activeCardId.value) ?? null,
);
const activeUploadTask = computed(() => notifications.latestVisibleTaskByKind("body_upload"));
const isUploading = computed(
  () => uploading.value || activeUploadTask.value?.status === "running",
);

const filteredCards = computed(() => {
  const q = searchQuery.value.trim().toLowerCase();
  if (!q) return cards.value;
  return cards.value.filter(
    (c) => c.displayName.toLowerCase().includes(q) || c.gameId.toLowerCase().includes(q),
  );
});

const totalPages = computed(() => Math.max(1, Math.ceil(filteredCards.value.length / PAGE_SIZE)));
const pagedCards = computed(() => {
  const start = (currentPage.value - 1) * PAGE_SIZE;
  return filteredCards.value.slice(start, start + PAGE_SIZE);
});

const uploadableGames = computed(() => {
  // 单机/统一托管库游戏优先展示在前面
  return [...library.games].sort((a, b) => {
    const aRank = a.platformSource === "managed_body" || a.platformSource === "local" ? 0 : 1;
    const bRank = b.platformSource === "managed_body" || b.platformSource === "local" ? 0 : 1;
    if (aRank !== bRank) return aRank - bRank;
    return a.displayName.localeCompare(b.displayName);
  });
});

async function refreshStore(forceRefresh = false) {
  const currentRemoteId = remoteId.value;
  if (!currentRemoteId) return;
  try {
    const nextCards = await bodyStore.loadStore(currentRemoteId, { forceRefresh });
    if (activeCardId.value && !nextCards.some((c) => c.gameId === activeCardId.value)) {
      detailOpen.value = false;
      activeCardId.value = null;
    }
  } catch (err) {
    toast.push(`加载云端本体商店失败：${extractErrorMessage(err)}`, "error");
  }
}

async function handleQuickUpload() {
  const remote = sync.primaryRemote;
  if (!remote || !uploadGameId.value) {
    toast.push("请先选择要打包上传的游戏与可用云端远端", "warn");
    return;
  }
  uploading.value = true;
  try {
    const manifest = await bodyExtPackageGame(remote.remoteId, uploadGameId.value);
    toast.push(
      `纯净本体上传成功：${manifest.display_name}（${manifest.file_count} 文件，归档 ${formatBytes(manifest.archive_bytes)}）`,
      "success",
    );
    await refreshStore();
  } catch (err) {
    toast.push(`本体上传失败：${extractErrorMessage(err)}`, "error");
  } finally {
    uploading.value = false;
  }
}

function openCardDetail(card: StoreBodyCardView) {
  activeCardId.value = card.gameId;
  detailOpen.value = true;
}

async function handleCancelTransfer(transferId: string) {
  try {
    await notifications.cancelTransfer(transferId);
    toast.push("已发送取消指令", "info");
  } catch (err) {
    toast.push(`取消失败：${extractErrorMessage(err)}`, "error");
  }
}

async function handleRetryTransfer(transferId: string) {
  try {
    const res = await notifications.retryTransfer(transferId);
    if (res.kind === "body_install") {
      await library.loadGames();
      void library.loadCover(res.gameId, true);
    }
    toast.push(`${res.gameName}：${res.stage}`, "success");
    await refreshStore();
  } catch (err) {
    toast.push(`续传失败：${extractErrorMessage(err)}`, "error");
  }
}

async function handleDiscardTransfer(transferId: string) {
  try {
    const res = await notifications.discardTransfer(transferId);
    toast.push(`已清理暂存（释放 ${formatBytes(res.reclaimedBytes)}）`, "info");
  } catch (err) {
    toast.push(`清理失败：${extractErrorMessage(err)}`, "error");
  }
}

onMounted(() => {
  void refreshStore(false);
});

watch(
  () => sync.primaryRemote?.remoteId,
  () => {
    currentPage.value = 1;
    void refreshStore(false);
  },
);

watch(searchQuery, () => {
  currentPage.value = 1;
});

watch(totalPages, (maxPage) => {
  if (currentPage.value > maxPage) currentPage.value = maxPage;
});
</script>

<template>
  <section data-testid="body-archive-page" class="flex-1 overflow-y-auto p-6">
    <div class="mx-auto max-w-6xl space-y-5">
      <!-- 顶部标题与统一单机库状态条 -->
      <div class="flex flex-wrap items-start justify-between gap-4">
        <div>
          <h1 class="flex items-center gap-2 text-xl font-semibold text-white">
            <FolderArchive :size="20" class="text-live" />
            本体云库 · 单机游戏商店
          </h1>
          <p class="mt-1 text-xs text-slate-400">
            云端纯净游戏本体一览（打包自动剔除存档）：换机后一键下载进统一单机托管库，并自动恢复封面、规则与最新存档。
          </p>
        </div>

        <button
          type="button"
          class="inline-flex items-center gap-1.5 rounded-lg border border-slate-700/80 bg-surface px-3 py-1.5 text-xs text-slate-300 hover:border-slate-600 hover:text-white cursor-pointer"
          @click="library.setView('settings')"
        >
          <HardDrive :size="13" class="text-brand" />
          <span class="max-w-64 truncate font-mono text-[11px]">
            {{
              settings.settings.managedLibraryRoot
                ? `统一库：${settings.settings.managedLibraryRoot}`
                : "未设置统一单机库目录（点击配置）"
            }}
          </span>
        </button>
      </div>

      <!-- 工具栏：搜索 + 快速上传 + 刷新 -->
      <div class="flex flex-wrap items-center gap-3 rounded-xl border border-slate-800 bg-surface p-4 text-xs">
        <div class="relative min-w-52 flex-1">
          <Search :size="14" class="pointer-events-none absolute left-3 top-1/2 -translate-y-1/2 text-slate-500" />
          <input
            v-model="searchQuery"
            data-testid="store-search-input"
            type="text"
            placeholder="搜索云端游戏名称或 ID..."
            class="w-full rounded-lg border border-slate-700 bg-canvas py-2 pl-9 pr-3 text-white placeholder:text-slate-500 focus:border-brand focus:outline-none"
          />
        </div>

        <select
          v-model="uploadGameId"
          data-testid="store-upload-select"
          class="min-w-48 rounded-lg border border-slate-700 bg-canvas px-3 py-2 text-white"
        >
          <option value="">选择本机游戏上传本体...</option>
          <option v-for="g in uploadableGames" :key="g.gameId" :value="g.gameId">
            {{ g.displayName }} [{{ g.platformSource }}]
          </option>
        </select>

        <button
          type="button"
          data-testid="store-upload-body-btn"
          :disabled="!uploadGameId || !sync.primaryRemote || isUploading"
          class="inline-flex items-center gap-1.5 rounded-lg bg-brand px-3.5 py-2 font-semibold text-white hover:bg-blue-500 disabled:opacity-45 cursor-pointer"
          @click="handleQuickUpload"
        >
          <Loader2 v-if="isUploading" :size="13" class="animate-spin" />
          <Upload v-else :size="13" />
          {{
            isUploading
              ? activeUploadTask
                ? `打包上传中 (${activeUploadTask.percent}%)`
                : "正在打包上传..."
              : "上传纯净本体"
          }}
        </button>

        <button
          type="button"
          data-testid="store-refresh-btn"
          :disabled="!sync.primaryRemote || refreshing"
          class="inline-flex items-center gap-1.5 rounded-lg border border-slate-700 bg-elevated px-3.5 py-2 text-slate-200 hover:bg-slate-700 disabled:opacity-45 cursor-pointer"
          @click="refreshStore(true)"
        >
          <RefreshCw :size="13" :class="{ 'animate-spin': refreshing }" />
          {{ refreshing && cards.length ? "同步索引中..." : "刷新商店" }}
        </button>
      </div>

      <TransferProgressCard
        v-if="activeUploadTask"
        :task="activeUploadTask"
        :busy="Boolean(notifications.busyTransferIds[activeUploadTask.transferId])"
        :cancelling="Boolean(notifications.cancellingTransferIds[activeUploadTask.transferId])"
        test-id="store-upload-progress"
        @cancel="handleCancelTransfer"
        @retry="handleRetryTransfer"
        @discard="handleDiscardTransfer"
      />

      <!-- 未配置远端状态 -->
      <div
        v-if="!sync.primaryRemote"
        class="rounded-xl border border-slate-800 bg-surface p-10 text-center text-xs text-slate-400"
      >
        <p>请先在「云同步」配置并解锁云端远端（如百度网盘 / WebDAV / S3），即可浏览和安装云端游戏本体。</p>
        <button
          type="button"
          class="mt-3 rounded-lg bg-brand px-4 py-2 font-semibold text-white hover:bg-blue-500 cursor-pointer"
          @click="library.setView('sync')"
        >
          前往云同步配置
        </button>
      </div>

      <!-- 商店封面卡片网格 -->
      <div v-else-if="loading && !cards.length" class="py-16 text-center text-xs text-slate-400">
        正在从云端拉取本体商店与封面...
      </div>

      <div
        v-else-if="!filteredCards.length"
        class="rounded-xl border border-dashed border-slate-800 bg-surface/60 p-12 text-center text-xs text-slate-400"
      >
        <CloudDownload :size="28" class="mx-auto mb-2 text-slate-600" />
        <p>{{ cards.length ? "没有匹配的云端游戏" : "云端本体商店暂无游戏，可从上方选择一款单机游戏上传纯净本体。" }}</p>
      </div>

      <div v-else class="space-y-4">
        <div class="grid grid-cols-1 gap-4 sm:grid-cols-2 lg:grid-cols-3">
          <button
            v-for="card in pagedCards"
            :key="card.gameId"
            type="button"
            :data-testid="`store-card-${card.gameId}`"
            class="group flex flex-col overflow-hidden rounded-xl border border-slate-800 bg-surface text-left transition hover:border-brand/60 hover:shadow-lg hover:shadow-black/30 cursor-pointer"
            @click="openCardDetail(card)"
          >
            <div class="relative aspect-[16/9] w-full overflow-hidden bg-slate-900">
              <GameCoverThumb
                :game-id="card.gameId"
                :display-name="card.displayName"
                :cover-override="card.cover"
                size="card"
              />
              <span
                :class="[
                  'absolute left-2.5 top-2.5 inline-flex items-center gap-1 rounded-full px-2.5 py-0.5 text-[11px] font-semibold backdrop-blur-xs',
                  card.localBodyPresent
                    ? 'bg-emerald-950/85 text-guard'
                    : card.inLocalLibrary
                      ? 'bg-amber-950/85 text-amber-300'
                      : 'bg-blue-950/85 text-blue-200',
                ]"
              >
                <CheckCircle2 v-if="card.localBodyPresent" :size="11" />
                {{ card.localBodyPresent ? "已在游戏库" : card.inLocalLibrary ? "本地已卸载" : "可下载" }}
              </span>
              <span
                class="absolute right-2.5 top-2.5 rounded-md bg-black/70 px-2 py-0.5 font-mono text-[11px] text-slate-100 backdrop-blur-xs"
              >
                {{ formatBytes(card.latestArchiveBytes) }}
              </span>
            </div>

            <div class="flex flex-1 flex-col justify-between p-4">
              <div>
                <h3 class="truncate text-sm font-semibold text-white group-hover:text-blue-200">
                  {{ card.displayName }}
                </h3>
                <p class="mt-0.5 truncate font-mono text-[11px] text-slate-500">
                  {{ card.gameId }}
                </p>
              </div>
              <div class="mt-3 flex items-center justify-between border-t border-slate-800/80 pt-2.5 text-[11px] text-slate-400">
                <span>{{ card.versionCount }} 版本 · {{ card.latestFileCount }} 文件</span>
                <span class="font-medium text-brand group-hover:translate-x-0.5 transition">
                  版本与安装 →
                </span>
              </div>
            </div>
          </button>
        </div>

        <div
          v-if="filteredCards.length > PAGE_SIZE"
          data-testid="store-pagination"
          class="flex items-center justify-between rounded-xl border border-slate-800 bg-surface px-4 py-2.5 text-xs text-slate-400"
        >
          <span>共 {{ filteredCards.length }} 款 · 第 {{ currentPage }} / {{ totalPages }} 页</span>
          <div class="flex items-center gap-2">
            <button
              type="button"
              data-testid="store-prev-page-btn"
              :disabled="currentPage <= 1"
              class="inline-flex items-center gap-1 rounded-lg border border-slate-700 bg-elevated px-2.5 py-1 text-slate-200 hover:bg-slate-700 disabled:opacity-40 cursor-pointer"
              @click="currentPage--"
            >
              <ChevronLeft :size="13" />
              上一页
            </button>
            <button
              type="button"
              data-testid="store-next-page-btn"
              :disabled="currentPage >= totalPages"
              class="inline-flex items-center gap-1 rounded-lg border border-slate-700 bg-elevated px-2.5 py-1 text-slate-200 hover:bg-slate-700 disabled:opacity-40 cursor-pointer"
              @click="currentPage++"
            >
              下一页
              <ChevronRight :size="13" />
            </button>
          </div>
        </div>
      </div>
    </div>

    <BodyStoreDetailDialog
      v-if="sync.primaryRemote"
      v-model:open="detailOpen"
      :card="activeCard"
      :remote-id="sync.primaryRemote.remoteId"
      @installed="refreshStore"
      @deleted="refreshStore"
    />
  </section>
</template>
