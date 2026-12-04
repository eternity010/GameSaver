<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watch } from "vue";
import { AlertTriangle, ChevronLeft, ChevronRight, CloudDownload, CloudUpload, Gamepad2, RefreshCw, Trash2, X } from "@lucide/vue";
import { forgetCloudGameCoverUrl, getCloudGameCoverPath, getCloudGameCoverUrl, getVerifiedCloudGameCoverUrl, rememberCloudGameCoverUrl, type CloudGameSummary, type CloudGameVersion } from "../api";

const props = defineProps<{
  games: CloudGameSummary[];
  pendingStoreUploadKeys: ReadonlySet<string>;
  search: string;
  loading: boolean;
  loaded?: boolean;
  syncing?: boolean;
  loadError: string;
  installUid: string;
  installProgress: number;
  installMessage: string;
  installError: string;
  installNotice: string;
  feedbackGameKey: string;
  page: number;
  pageSize?: number;
  totalCount: number;
  totalPages: number;
  hasMore: boolean;
}>();

const emit = defineEmits<{
  install: [game: CloudGameSummary, version: CloudGameVersion];
  deleteVersion: [game: CloudGameSummary, version: CloudGameVersion];
  retry: [];
  refresh: [];
  pageChange: [page: number];
}>();

const visibleGames = computed(() => {
  const keyword = props.search.trim().toLocaleLowerCase();
  if (!keyword) return props.games;
  return props.games.filter((game) => {
    return (
      game.displayName.toLocaleLowerCase().includes(keyword) ||
      (game.gameKey && game.gameKey.toLocaleLowerCase().includes(keyword))
    );
  });
});

const pageItems = computed(() => {
  const current = props.page;
  const total = Math.max(1, props.totalPages);
  if (total <= 7) {
    return Array.from({ length: total }, (_, i) => i + 1);
  }
  const items: (number | string)[] = [];
  items.push(1);
  if (current > 3) {
    items.push("...");
  }
  const start = Math.max(2, current - 1);
  const end = Math.min(total - 1, current + 1);
  for (let i = start; i <= end; i++) {
    items.push(i);
  }
  if (current < total - 2) {
    items.push("...");
  }
  items.push(total);
  return items;
});

const selectedGame = ref<CloudGameSummary | null>(null);
const selectedVersion = ref<CloudGameVersion | null>(null);
const detailFeedbackMatches = computed(() => {
  const game = selectedGame.value;
  return Boolean(game && props.feedbackGameKey && cloudGameKey(game) === props.feedbackGameKey);
});
const storeCoverUrls = ref<Record<string, string>>({});
let coverLoadGeneration = 0;

const hasRenderedData = computed(() => Boolean(props.loaded) || props.games.length > 0);
const initialLoading = computed(() => props.loading && !hasRenderedData.value);
const refreshing = computed(() => (props.loading || Boolean(props.syncing)) && hasRenderedData.value);
const blockingError = computed(() => Boolean(props.loadError) && !hasRenderedData.value);
const inlineError = computed(() => Boolean(props.loadError) && hasRenderedData.value);

async function loadStoreCovers(games: CloudGameSummary[]) {
  const generation = ++coverLoadGeneration;
  const pending = games.filter((game) => game.hasCover);
  const nextUrls: Record<string, string> = {};
  const missing: CloudGameSummary[] = [];
  for (const game of pending) {
    const key = cloudGameKey(game);
    const url = getCloudGameCoverUrl(key, JSON.stringify(game.coverFile));
    if (storeCoverUrls.value[key] === url || getVerifiedCloudGameCoverUrl(key) === url) {
      nextUrls[key] = url;
    } else {
      missing.push(game);
    }
  }
  storeCoverUrls.value = nextUrls;
  if (!missing.length) return;
  let nextIndex = 0;
  await Promise.all(Array.from({ length: Math.min(3, missing.length) }, async () => {
    while (generation === coverLoadGeneration && nextIndex < missing.length) {
      const game = missing[nextIndex++];
      const key = cloudGameKey(game);
      const url = getCloudGameCoverUrl(key, JSON.stringify(game.coverFile));
      try {
        const path = await getCloudGameCoverPath(key, game.coverFile);
        if (generation !== coverLoadGeneration) return;
        if (path) {
          rememberCloudGameCoverUrl(key, url);
          storeCoverUrls.value[key] = url;
        }
      } catch (reason) {
        if (generation !== coverLoadGeneration) return;
        console.warn("读取商店封面失败", key, reason);
      }
    }
  }));
}

function handleCoverError(game: CloudGameSummary) {
  const key = cloudGameKey(game);
  forgetCloudGameCoverUrl(key);
  delete storeCoverUrls.value[key];
}

function cloudGameKey(game: CloudGameSummary): string {
  return game.gameKey || game.gameUid;
}

function openDetail(game: CloudGameSummary) {
  selectedGame.value = game;
  selectedVersion.value = latestVersion(game);
}

function closeDetail() {
  selectedGame.value = null;
  selectedVersion.value = null;
}

function selectVersion(version: CloudGameVersion) {
  selectedVersion.value = version;
}

function sortedVersions(game: CloudGameSummary): CloudGameVersion[] {
  return [...game.versions].sort((a, b) => {
    const timeA = a.createdAt ? Number(a.createdAt) : 0;
    const timeB = b.createdAt ? Number(b.createdAt) : 0;
    if (timeA !== timeB) return timeB - timeA;
    return (b.fsId || 0) - (a.fsId || 0);
  });
}

function latestVersion(game: CloudGameSummary): CloudGameVersion | null {
  const sorted = sortedVersions(game);
  return sorted.find((version) => version.path === game.packagePath && version.fsId === game.packageFsId) || sorted[0] || null;
}

function versionSelected(version: CloudGameVersion): boolean {
  return selectedVersion.value?.fsId === version.fsId;
}

function isLatestVersion(game: CloudGameSummary, version: CloudGameVersion): boolean {
  const sorted = sortedVersions(game);
  return sorted[0]?.fsId === version.fsId || sorted[0]?.versionId === version.versionId;
}

function packageSize(bytes: number): string {
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  if (bytes < 1024 * 1024 * 1024) return `${(bytes / 1024 / 1024).toFixed(1)} MB`;
  return `${(bytes / 1024 / 1024 / 1024).toFixed(2)} GB`;
}

function downloadLabel(game: CloudGameSummary): string {
  if (props.installUid === game.gameUid) return "安装中";
  return game.installed ? "下载并替换本地版本" : "下载并安装";
}

function versionStatus(version: CloudGameVersion): string {
  if (version.syncState === "synced") return "可下载";
  if (version.syncState === "mismatch") return "需要检查";
  return "待确认";
}

function createdLabel(value?: string): string {
  if (!value) return "时间未知";
  const timestamp = Number(value);
  const ms = Number.isFinite(timestamp)
    ? (timestamp < 1e11 ? timestamp * 1000 : timestamp)
    : Date.parse(value);
  const date = new Date(ms);
  if (isNaN(date.getTime())) return value;
  const year = date.getFullYear();
  const month = String(date.getMonth() + 1).padStart(2, "0");
  const day = String(date.getDate()).padStart(2, "0");
  const hours = String(date.getHours()).padStart(2, "0");
  const minutes = String(date.getMinutes()).padStart(2, "0");
  return `${year}/${month}/${day} ${hours}:${minutes}`;
}

function handleKeydown(event: KeyboardEvent) {
  if (event.key === "Escape" && selectedGame.value) closeDetail();
}

watch(
  () => props.games,
  (games) => {
    void loadStoreCovers(games);
    const openedGame = selectedGame.value;
    if (!openedGame) return;

    const refreshedGame = games.find((game) => cloudGameKey(game) === cloudGameKey(openedGame));
    if (!refreshedGame) {
      closeDetail();
      return;
    }

    const openedVersion = selectedVersion.value;
    selectedGame.value = refreshedGame;
    selectedVersion.value = openedVersion
      ? refreshedGame.versions.find((version) => version.fsId === openedVersion.fsId) || latestVersion(refreshedGame)
      : latestVersion(refreshedGame);
  },
  { immediate: true },
);

onMounted(() => window.addEventListener("keydown", handleKeydown));
onUnmounted(() => {
  coverLoadGeneration++;
  window.removeEventListener("keydown", handleKeydown);
  storeCoverUrls.value = {};
});
</script>

<template>
  <section class="steam-store-page page-enter">
    <div class="steam-store-bar">
      <p class="steam-store-lead">从百度网盘下载游戏本体包，安装完成后自动加入本地游戏库。</p>
      <div class="steam-store-bar-actions">
        <span v-if="syncing" class="steam-store-syncing" role="status">
          <span class="loader loader-inline"></span>正在同步云端
        </span>
        <div class="steam-store-stat">
          <CloudUpload :size="15" />
          <span v-if="search.trim()">搜索结果 {{ totalCount }} 款 · 第 {{ page }} / {{ totalPages }} 页</span>
          <span v-else>共 {{ totalCount }} 款云端游戏 · 第 {{ page }} / {{ totalPages }} 页</span>
        </div>
        <button class="secondary-button compact-button" type="button" :disabled="loading || syncing" title="刷新云端游戏列表" @click="emit('refresh')">
          <RefreshCw :size="14" :class="{ spin: loading || syncing }" />刷新
        </button>
      </div>
    </div>

    <div v-if="initialLoading" class="state-panel store-empty"><span class="loader"></span><strong>正在读取云端游戏</strong></div>
    <div v-else-if="blockingError" class="state-panel error-state store-empty"><strong>云端游戏读取失败</strong><p>{{ loadError }}</p><button type="button" @click="emit('retry')">重试</button></div>
    <template v-else>
      <div v-if="inlineError" class="store-refresh-error" role="alert">
        <AlertTriangle :size="16" />
        <span>云端同步失败：{{ loadError }}</span>
        <button type="button" @click="emit('retry')">重试</button>
      </div>
      <div v-if="!visibleGames.length" class="state-panel empty-state store-empty">
        <div class="empty-icon"><Gamepad2 :size="28" /></div>
        <strong>{{ totalCount ? "没有匹配的云端游戏" : "还没有可下载的游戏" }}</strong>
        <p>{{ totalCount ? "调整搜索关键词后重试。" : "完成百度网盘授权并上传游戏本体后，云端游戏会显示在这里。" }}</p>
      </div>

      <div v-else class="steam-store-grid" :class="{ 'is-refreshing': refreshing && !syncing }">
      <article
        v-for="game in visibleGames"
        :key="game.gameKey || game.gameUid"
        class="steam-store-card"
        role="button"
        tabindex="0"
        :aria-label="`查看 ${game.displayName} 的云端详情`"
        @click="openDetail(game)"
        @keydown.enter.prevent="openDetail(game)"
        @keydown.space.prevent="openDetail(game)"
      >
        <div class="steam-store-cover">
          <img
            v-if="storeCoverUrls[game.gameKey || game.gameUid]"
            :src="storeCoverUrls[game.gameKey || game.gameUid]"
            :alt="`${game.displayName} 封面`"
            class="steam-store-cover-img"
            @error="handleCoverError(game)"
          />
          <Gamepad2 v-else :size="38" />
          <div class="steam-store-cover-top">
            <div class="steam-store-cover-badges">
              <span class="store-pill" :class="game.installed ? 'store-pill-installed' : 'store-pill-available'">
                {{ game.installed ? "已在游戏库" : "可下载" }}
              </span>
              <span v-if="game.installed && pendingStoreUploadKeys.has(game.gameKey)" class="store-pill store-pill-upload">
                待上传商店
              </span>
            </div>
            <span class="store-size-chip">{{ packageSize(game.packageSize) }}</span>
          </div>
        </div>

        <div class="steam-store-body">
          <h2 class="steam-store-title" :title="game.displayName">{{ game.displayName }}</h2>
          <div class="steam-store-meta">
            <span>{{ game.versions.length }} 个云端版本</span>
            <span>·</span>
            <span>{{ game.fileCount?.toLocaleString() || "未知" }} 个文件</span>
            <template v-if="game.totalBytes">
              <span>·</span>
              <span>安装后 {{ packageSize(game.totalBytes) }}</span>
            </template>
          </div>

          <div v-if="installUid === game.gameUid" class="store-install-progress">
            <div class="task-progress-heading"><span>{{ installMessage }}</span><strong>{{ installProgress }}%</strong></div>
            <div class="progress-track"><span :style="{ width: `${installProgress}%` }"></span></div>
          </div>

          <div v-else class="steam-store-footer">
            <span class="steam-store-version-tag">ZIP 本体包</span>
            <span class="steam-store-cta-hint">查看云端详情 <ChevronRight :size="14" /></span>
          </div>
        </div>
      </article>
      </div>
    </template>

    <p v-if="installNotice && !selectedGame" class="notice-message store-install-notice" role="status">{{ installNotice }}</p>
    <p v-if="installError && !selectedGame" class="error-message store-install-error" role="alert">{{ installError }}</p>
    <nav v-if="!blockingError && totalCount > 0" class="store-pagination" aria-label="云端游戏分页">
      <button
        class="pagination-btn"
        type="button"
        :disabled="loading || page <= 1"
        title="上一页"
        aria-label="上一页"
        @click="emit('pageChange', page - 1)"
      >
        <ChevronLeft :size="18" />
      </button>
      <div class="pagination-pages">
        <template v-for="(item, idx) in pageItems" :key="idx">
          <span v-if="item === '...'" class="pagination-ellipsis">…</span>
          <button
            v-else
            type="button"
            class="pagination-num"
            :class="{ active: item === page }"
            :disabled="loading || item === page"
            :title="`前往第 ${item} 页`"
            @click="emit('pageChange', Number(item))"
          >
            {{ item }}
          </button>
        </template>
      </div>
      <button
        class="pagination-btn"
        type="button"
        :disabled="loading || page >= totalPages || !hasMore"
        title="下一页"
        aria-label="下一页"
        @click="emit('pageChange', page + 1)"
      >
        <ChevronRight :size="18" />
      </button>
      <span class="pagination-summary">
        第 {{ page }} / {{ totalPages }} 页（共 {{ totalCount }} 项）
      </span>
    </nav>
  </section>

  <Teleport to="body">
    <div v-if="selectedGame && selectedVersion" class="store-detail-overlay" @click.self="closeDetail">
      <section class="store-detail-dialog" role="dialog" aria-modal="true" :aria-label="`${selectedGame.displayName} 云端游戏详情`">
        <header class="store-modal-hero">
          <div
            v-if="storeCoverUrls[selectedGame.gameKey || selectedGame.gameUid]"
            class="store-modal-hero-backdrop"
            :style="{ backgroundImage: `url(${storeCoverUrls[selectedGame.gameKey || selectedGame.gameUid]})` }"
            aria-hidden="true"
          ></div>
          <div class="store-modal-hero-scrim" aria-hidden="true"></div>
          <div class="store-modal-hero-inner">
            <div>
              <p class="eyebrow">云端游戏详情</p>
              <h2>{{ selectedGame.displayName }}</h2>
            </div>
            <button class="icon-button" type="button" title="关闭详情" aria-label="关闭详情" @click="closeDetail"><X :size="18" /></button>
          </div>
        </header>

        <div class="store-detail-content">
          <div class="store-detail-overview">
            <div class="store-detail-cover">
              <img
                v-if="storeCoverUrls[selectedGame.gameKey || selectedGame.gameUid]"
                :src="storeCoverUrls[selectedGame.gameKey || selectedGame.gameUid]"
                :alt="`${selectedGame.displayName} 封面`"
                class="store-detail-cover-image"
              />
              <template v-else>
                <Gamepad2 :size="46" />
                <span>ZIP 本体包</span>
              </template>
            </div>
            <div class="store-detail-summary">
              <span class="store-status-label" :class="{ installed: selectedGame.installed }">{{ selectedGame.installed ? "已在游戏库" : "可下载" }}</span>
              <p>{{ selectedGame.installed ? "可选择云端版本，确认后替换本地唯一版本；已配置的受保护存档会保留。" : "选择一个云端版本后下载并安装到游戏库。" }}</p>
              <dl class="store-detail-facts">
                <div><dt>云端版本</dt><dd>{{ selectedGame.versions.length }} 个</dd></div>
                <div><dt>游戏文件</dt><dd>{{ selectedGame.fileCount?.toLocaleString() || "未知" }} 个</dd></div>
                <div><dt>安装大小</dt><dd>{{ selectedGame.totalBytes ? packageSize(selectedGame.totalBytes) : "未知" }}</dd></div>
              </dl>
            </div>
          </div>

          <section class="store-detail-versions" aria-label="云端版本">
            <div class="store-detail-section-heading"><div><h3>云端版本</h3><p>选择要下载的版本；删除只影响百度网盘中的本体包。</p></div><span>{{ selectedGame.versions.length }} 个</span></div>
            <article v-for="(version, vIdx) in sortedVersions(selectedGame)" :key="version.fsId" class="store-version-option" :class="{ selected: versionSelected(version) }" role="button" tabindex="0" :aria-label="`选择云端版本 ${version.versionId}`" @click="selectVersion(version)" @keydown.enter.prevent="selectVersion(version)" @keydown.space.prevent="selectVersion(version)">
              <span class="version-radio-dot" aria-hidden="true"></span>
              <div class="store-version-copy">
                <div class="store-version-title-row">
                  <strong>{{ version.versionId }}</strong>
                  <span v-if="vIdx === 0" class="version-badge latest-badge">最新版本</span>
                  <span v-if="version.syncState === 'synced'" class="version-badge synced-badge">本地已同步</span>
                </div>
                <span>{{ createdLabel(version.createdAt) }} · {{ packageSize(version.size) }}</span>
              </div>
              <div class="store-version-meta"><span>{{ version.fileCount?.toLocaleString() || "未知" }} 个文件</span><strong :class="{ 'status-synced': version.syncState === 'synced' }">{{ versionStatus(version) }}</strong></div>
              <button class="icon-button danger-button" type="button" :disabled="!!installUid" title="删除这个云端版本" :aria-label="`删除云端版本 ${version.versionId}`" @click.stop="emit('deleteVersion', selectedGame, version)"><Trash2 :size="16" /></button>
            </article>
          </section>

          <div v-if="installUid === selectedGame.gameUid" class="store-detail-progress"><div class="task-progress-heading"><span>{{ installMessage }}</span><strong>{{ installProgress }}%</strong></div><div class="progress-track"><span :style="{ width: `${installProgress}%` }"></span></div></div>
          <p v-if="installError && detailFeedbackMatches" class="error-message store-detail-message" role="alert">{{ installError }}</p>
          <p v-if="installNotice && detailFeedbackMatches" class="notice-message store-detail-message" role="status">{{ installNotice }}</p>
        </div>

        <footer class="store-detail-footer">
          <div class="store-detail-selection"><span>已选择</span><strong>{{ selectedVersion.versionId }}</strong><small>{{ packageSize(selectedVersion.size) }}</small></div>
          <button class="primary-button" type="button" :disabled="!!installUid" @click="emit('install', selectedGame, selectedVersion)"><CloudDownload :size="16" />{{ downloadLabel(selectedGame) }}</button>
        </footer>
      </section>
    </div>
  </Teleport>
</template>
