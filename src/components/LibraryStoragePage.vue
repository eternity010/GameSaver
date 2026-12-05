<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref } from "vue";
import { ArrowLeft, ChevronRight, FolderOpen, Gamepad2, HardDrive, Package, RefreshCw, Search, Trash2 } from "@lucide/vue";
import {
  confirmAction,
  deleteGameBodyPackage,
  getLibraryStorageOverview,
  getTask,
  listGameBodyVersions,
  openPathInExplorer,
  type LibraryStorageOverview,
} from "../api";
import {
  getCachedStorageOverview,
  getStorageCacheEpoch,
  invalidateLocalStorageCaches,
  rememberStorageOverview,
} from "../cacheControl";
import type { Game } from "../domain/game";
import { showToast } from "../toast";

type StorageSort = "total" | "gameBytes" | "packageBytes" | "saveBytes" | "name";

const props = withDefaults(defineProps<{
  games?: Game[];
  coverUrls?: Record<string, string>;
  runningGameUids?: ReadonlySet<string>;
}>(), {
  games: () => [],
  coverUrls: () => ({}),
  runningGameUids: () => new Set<string>(),
});

const emit = defineEmits<{
  back: [];
  openGame: [gameUid: string];
  refreshLibrary: [];
}>();

const initialCache = getCachedStorageOverview();
const overview = ref<LibraryStorageOverview | null>(initialCache?.data ?? null);
const measuredAt = ref(initialCache?.measuredAt ?? "");
const loading = ref(false);
const syncing = ref(false);
const error = ref("");
const actionNotice = ref("");
const actionError = ref("");
const cleaningUid = ref("");
const searchQuery = ref("");
const onlyWithPackages = ref(false);
const sortBy = ref<StorageSort>("total");
let disposed = false;

const categories = [
  { key: "gameBytes", label: "游戏本体", color: "#66c0f4" },
  { key: "packageBytes", label: "本地 ZIP", color: "#a78bfa" },
  { key: "saveBytes", label: "独占存档", color: "#4dd89e" },
] as const;

const gameByUid = computed(() => {
  const map = new Map<string, Game>();
  for (const game of props.games) {
    map.set(game.gameUid, game);
  }
  return map;
});

const allRows = computed(() => (overview.value?.games ?? [])
  .map((game) => ({
    ...game,
    total: game.gameBytes + game.packageBytes + game.saveBytes,
    managedPath: gameByUid.value.get(game.gameUid)?.managedPath || "",
  })));

const totalPackageBytes = computed(() =>
  allRows.value.reduce((acc, row) => acc + row.packageBytes, 0),
);

const gamesWithPackageCount = computed(() =>
  allRows.value.filter((row) => row.packageBytes > 0).length,
);

const rows = computed(() => {
  const keyword = searchQuery.value.trim().toLocaleLowerCase();
  const filtered = allRows.value.filter((row) => {
    if (onlyWithPackages.value && row.packageBytes <= 0) return false;
    if (keyword && !row.displayName.toLocaleLowerCase().includes(keyword)) return false;
    return true;
  });
  return [...filtered].sort((left, right) => {
    if (sortBy.value === "name") {
      return left.displayName.localeCompare(right.displayName, "zh-CN");
    }
    const diff = right[sortBy.value] - left[sortBy.value];
    return diff !== 0 ? diff : left.displayName.localeCompare(right.displayName, "zh-CN");
  });
});

const scale = computed(() => Math.max(1, ...rows.value.map((row) => row.total)));

const masterSegments = computed(() => {
  const data = overview.value;
  if (!data) return [];
  const gameTotal = data.games.reduce((acc, g) => acc + g.gameBytes, 0);
  const pkgTotal = data.games.reduce((acc, g) => acc + g.packageBytes, 0);
  const saveTotal = data.games.reduce((acc, g) => acc + g.saveBytes, 0) + data.sharedSaveBytes;
  const otherTotal = data.otherBytes;
  const sum = Math.max(1, gameTotal + pkgTotal + saveTotal + otherTotal);
  return [
    { key: "games", label: "游戏本体", bytes: gameTotal, pct: (gameTotal / sum) * 100, color: "#66c0f4" },
    { key: "packages", label: "本地 ZIP", bytes: pkgTotal, pct: (pkgTotal / sum) * 100, color: "#a78bfa" },
    { key: "saves", label: "存档文件", bytes: saveTotal, pct: (saveTotal / sum) * 100, color: "#4dd89e" },
    { key: "other", label: "其他受管", bytes: otherTotal, pct: (otherTotal / sum) * 100, color: "#f0bc63" },
  ].filter((seg) => seg.bytes > 0);
});

const formatter = new Intl.NumberFormat("zh-CN", { maximumFractionDigits: 1 });

function sizeLabel(bytes: number | null): string {
  if (bytes === null) return "未知";
  const units = ["B", "KB", "MB", "GB", "TB"];
  let value = bytes;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit++;
  }
  return formatter.format(value) + " " + units[unit];
}

function cleanDisplayPath(rawPath: string): string {
  return rawPath.replace(/^\\\\\?\\UNC\\/i, "\\\\").replace(/^\\\\\?\\/i, "");
}

async function openFolder(rawPath: string) {
  const cleaned = cleanDisplayPath(rawPath).trim();
  if (!cleaned) return;
  actionError.value = "";
  try {
    await openPathInExplorer(cleaned);
  } catch (reason) {
    actionError.value = `打开目录失败：${String(reason)}`;
  }
}

async function waitForDeleteTask(taskId: string): Promise<void> {
  const deadline = Date.now() + 30_000;
  while (!disposed && Date.now() < deadline) {
    const task = await getTask(taskId);
    if (task.status === "success") return;
    if (task.status === "failed" || task.status === "cancelled" || task.status === "interrupted") {
      throw new Error(task.error || task.message || "删除本地 ZIP 失败");
    }
    await new Promise((resolve) => setTimeout(resolve, 180));
  }
  if (!disposed) {
    throw new Error("等待删除本地 ZIP 超时，请在下载与传输中心查看进度");
  }
}

async function cleanupLocalPackages(row: { gameUid: string; displayName: string; packageBytes: number }) {
  if (cleaningUid.value || row.packageBytes <= 0 || props.runningGameUids.has(row.gameUid)) return;
  actionError.value = "";
  actionNotice.value = "";
  cleaningUid.value = row.gameUid;
  try {
    const versions = await listGameBodyVersions(row.gameUid);
    const localPackages = versions.filter((version) => Boolean(version.packagePath));
    if (!localPackages.length) {
      actionNotice.value = `「${row.displayName}」当前没有可清理的本地 ZIP 缓存，已刷新统计。`;
      invalidateLocalStorageCaches();
      await refresh(false);
      return;
    }
    const confirmed = await confirmAction(
      `将删除「${row.displayName}」的 ${localPackages.length} 个本地 ZIP 缓存（约 ${sizeLabel(row.packageBytes)}）。\n不会影响游戏本体、本地存档或百度网盘上的云端包。确定清理吗？`,
    );
    if (!confirmed) return;

    for (const version of localPackages) {
      if (disposed) return;
      const taskId = await deleteGameBodyPackage(row.gameUid, version.versionId);
      await waitForDeleteTask(taskId);
    }
    if (disposed) return;
    actionNotice.value = `已清理「${row.displayName}」的 ${localPackages.length} 个本地 ZIP 缓存（释放约 ${sizeLabel(row.packageBytes)}）。`;
    showToast(`已释放「${row.displayName}」约 ${sizeLabel(row.packageBytes)} 本地 ZIP 缓存`, { kind: "success" });
    invalidateLocalStorageCaches();
    emit("refreshLibrary");
    await refresh(true);
  } catch (reason) {
    if (!disposed) {
      actionError.value = `清理「${row.displayName}」本地 ZIP 失败：${String(reason)}`;
      showToast(`清理「${row.displayName}」本地 ZIP 失败`, { kind: "error" });
    }
  } finally {
    if (!disposed) cleaningUid.value = "";
  }
}

async function refresh(silent = false) {
  if (loading.value || syncing.value) return;
  const startedEpoch = getStorageCacheEpoch();
  if (silent && overview.value) {
    syncing.value = true;
  } else {
    loading.value = true;
  }
  error.value = "";
  try {
    const result = await getLibraryStorageOverview();
    if (disposed) return;
    const stamp = new Date().toLocaleTimeString("zh-CN", { hour12: false });
    overview.value = result;
    measuredAt.value = stamp;
    rememberStorageOverview(result, stamp, startedEpoch);
  } catch (reason) {
    if (!disposed) error.value = String(reason);
  } finally {
    if (!disposed) {
      loading.value = false;
      syncing.value = false;
    }
  }
}

onMounted(() => {
  if (!initialCache) {
    void refresh(false);
  } else if (initialCache.stale) {
    void refresh(true);
  }
});

onUnmounted(() => {
  disposed = true;
});
</script>

<template>
  <section class="steam-storage-page page-enter" aria-labelledby="storage-heading">
    <header class="storage-hero">
      <div>
        <button class="storage-back-btn" type="button" @click="emit('back')"><ArrowLeft :size="15" />返回</button>
        <p class="eyebrow">本地磁盘管理</p>
        <h1 id="storage-heading">存储总览</h1>
        <p>查看游戏本体、本地 ZIP 缓存与存档占用，可就地打开目录或一键释放本机 ZIP 缓存。</p>
      </div>
      <div class="storage-hero-actions">
        <span v-if="syncing" class="storage-syncing-pill" role="status">
          <span class="loader loader-inline"></span>正在后台更新
        </span>
        <button class="secondary-button" type="button" :disabled="loading || syncing" @click="refresh(false)">
          <RefreshCw :size="15" :class="{ spin: loading || syncing }" />{{ loading ? "统计中" : "刷新统计" }}
        </button>
      </div>
    </header>

    <div v-if="error" class="error-message" role="alert">
      <strong>{{ overview ? "刷新失败，下方仍显示上次结果：" : "无法统计游戏库：" }}</strong>{{ error }}
    </div>
    <div v-else-if="loading && !overview" class="state-panel" role="status">
      <span class="loader"></span>
      <strong>正在读取游戏库文件大小</strong>
      <p>仅做只读统计，不会修改游戏或存档。</p>
    </div>

    <template v-if="overview">
      <section class="storage-disk-card">
        <div class="storage-disk-meta">
          <HardDrive :size="16" />
          <span :title="overview.libraryRoot">{{ overview.libraryRoot }}</span>
          <button
            class="storage-root-open-btn"
            type="button"
            title="在资源管理器中打开游戏库根目录"
            @click="openFolder(overview.libraryRoot)"
          >
            <FolderOpen :size="13" />打开根目录
          </button>
          <small v-if="measuredAt">统计于 {{ measuredAt }}</small>
        </div>

        <div v-if="masterSegments.length" class="storage-master-bar" aria-label="游戏库占用构成">
          <i
            v-for="seg in masterSegments"
            :key="seg.key"
            :style="{ width: `${seg.pct}%`, backgroundColor: seg.color }"
            :title="`${seg.label}：${sizeLabel(seg.bytes)}`"
          ></i>
        </div>

        <div v-if="masterSegments.length" class="storage-legend-bar">
          <span v-for="seg in masterSegments" :key="seg.key">
            <i :style="{ backgroundColor: seg.color }"></i>{{ seg.label }} {{ sizeLabel(seg.bytes) }}
          </span>
        </div>

        <dl class="storage-summary-grid">
          <div><dt>游戏库总占用</dt><dd>{{ sizeLabel(overview.totalBytes) }}</dd></div>
          <div><dt>所在磁盘剩余空间</dt><dd>{{ sizeLabel(overview.freeBytes) }}</dd></div>
          <div :class="{ 'is-reclaimable': totalPackageBytes > 0 }">
            <dt>可清理本地 ZIP</dt>
            <dd>{{ sizeLabel(totalPackageBytes) }}</dd>
            <small v-if="gamesWithPackageCount > 0">分布于 {{ gamesWithPackageCount }} 款游戏</small>
            <small v-else>当前无本地 ZIP 残留</small>
          </div>
          <div>
            <dt>共享存档与其他</dt>
            <dd>{{ sizeLabel(overview.sharedSaveBytes + overview.otherBytes) }}</dd>
            <small>共享存档 {{ sizeLabel(overview.sharedSaveBytes) }}</small>
          </div>
        </dl>
      </section>

      <section class="storage-list-card">
        <div class="storage-list-header">
          <div>
            <h2>各游戏占用</h2>
            <p>共 {{ rows.length }} / {{ allRows.length }} 款游戏 · 点击任意行进入详情管理</p>
          </div>
          <div class="storage-list-controls">
            <label class="storage-search-input">
              <Search :size="14" />
              <input v-model="searchQuery" type="search" placeholder="筛选游戏..." aria-label="筛选存储中的游戏" />
            </label>
            <button
              class="storage-filter-chip"
              :class="{ active: onlyWithPackages }"
              type="button"
              :disabled="!gamesWithPackageCount && !onlyWithPackages"
              @click="onlyWithPackages = !onlyWithPackages"
            >
              <Package :size="13" />
              <span>仅看含本地 ZIP ({{ gamesWithPackageCount }})</span>
            </button>
            <select v-model="sortBy" class="sort-select storage-sort-select" aria-label="存储排序方式">
              <option value="total">总占用从高到低</option>
              <option value="gameBytes">游戏本体从高到低</option>
              <option value="packageBytes">本地 ZIP 从高到低</option>
              <option value="saveBytes">独占存档从高到低</option>
              <option value="name">名称 (A-Z)</option>
            </select>
          </div>
        </div>

        <div class="storage-legend-bar storage-list-legend">
          <span v-for="category in categories" :key="category.key">
            <i :style="{ backgroundColor: category.color }"></i>{{ category.label }}
          </span>
        </div>

        <div v-if="actionNotice" class="notice-message storage-action-feedback" role="status">{{ actionNotice }}</div>
        <div v-if="actionError" class="error-message storage-action-feedback" role="alert">{{ actionError }}</div>

        <p v-if="!allRows.length" class="storage-footnote-text">游戏库还没有游戏。</p>
        <p v-else-if="!rows.length" class="storage-footnote-text">没有匹配当前筛选条件的游戏。</p>
        <ul v-else class="storage-rows-list">
          <li v-for="row in rows" :key="row.gameUid" class="storage-row-item">
            <button class="storage-row-btn" type="button" @click="emit('openGame', row.gameUid)">
              <span class="storage-row-thumb">
                <img
                  v-if="coverUrls[row.gameUid]"
                  :src="coverUrls[row.gameUid]"
                  :alt="`${row.displayName} 封面`"
                  loading="lazy"
                />
                <Gamepad2 v-else :size="16" />
              </span>
              <span class="storage-row-main">
                <strong>{{ row.displayName }}</strong>
                <span class="storage-row-bar" aria-hidden="true">
                  <i
                    v-for="category in categories"
                    :key="category.key"
                    :style="{ width: `${(row[category.key] / scale) * 100}%`, backgroundColor: category.color }"
                  ></i>
                </span>
                <span class="storage-breakdown-bar">
                  <span v-for="category in categories" :key="category.key">
                    {{ category.label }} <b>{{ sizeLabel(row[category.key]) }}</b>
                  </span>
                </span>
              </span>
              <strong class="storage-row-total">{{ sizeLabel(row.total) }}</strong>
              <ChevronRight :size="16" class="storage-row-chevron" aria-hidden="true" />
            </button>

            <div class="storage-row-actions">
              <button
                v-if="row.managedPath"
                class="storage-quick-btn"
                type="button"
                title="打开游戏本体目录"
                aria-label="打开游戏本体目录"
                @click="openFolder(row.managedPath)"
              >
                <FolderOpen :size="14" />
              </button>
              <button
                v-if="row.packageBytes > 0"
                class="storage-quick-btn is-clean"
                type="button"
                :disabled="Boolean(cleaningUid) || runningGameUids.has(row.gameUid)"
                :title="runningGameUids.has(row.gameUid) ? '游戏运行中，暂不可清理' : `清理本地 ZIP（约 ${sizeLabel(row.packageBytes)}）`"
                @click="cleanupLocalPackages(row)"
              >
                <Trash2 :size="13" />
                <span>{{ cleaningUid === row.gameUid ? "清理中..." : "清 ZIP" }}</span>
              </button>
            </div>
          </li>
        </ul>
      </section>

      <p class="storage-footnote-text">
        共享存档是被多个游戏共同引用的去重文件，无法归到单个游戏；统计结果会在当前会话内短暂缓存，随时可点击右上角「刷新统计」重新扫描。
      </p>
    </template>
  </section>
</template>
