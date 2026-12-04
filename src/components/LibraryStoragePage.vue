<script setup lang="ts">
import { computed, onMounted, ref } from "vue";
import { ArrowLeft, ChevronRight, HardDrive, RefreshCw } from "@lucide/vue";
import { getLibraryStorageOverview, type LibraryStorageOverview } from "../api";

const emit = defineEmits<{ back: []; openGame: [gameUid: string] }>();
const overview = ref<LibraryStorageOverview | null>(null);
const loading = ref(false);
const error = ref("");
const measuredAt = ref("");
const categories = [
  { key: "gameBytes", label: "游戏本体", color: "#66c0f4" },
  { key: "packageBytes", label: "本地 ZIP", color: "#a78bfa" },
  { key: "saveBytes", label: "独占存档", color: "#4dd89e" },
] as const;

const rows = computed(() => (overview.value?.games ?? [])
  .map((game) => ({ ...game, total: game.gameBytes + game.packageBytes + game.saveBytes }))
  .sort((left, right) => right.total - left.total || left.displayName.localeCompare(right.displayName)));

const scale = computed(() => Math.max(1, rows.value[0]?.total ?? 0));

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
  let unit = 0;
  while (bytes >= 1024 && unit < units.length - 1) {
    bytes /= 1024;
    unit++;
  }
  return formatter.format(bytes) + " " + units[unit];
}

async function refresh() {
  if (loading.value) return;
  loading.value = true;
  error.value = "";
  try {
    overview.value = await getLibraryStorageOverview();
    measuredAt.value = new Date().toLocaleTimeString("zh-CN", { hour12: false });
  } catch (reason) {
    error.value = String(reason);
  } finally {
    loading.value = false;
  }
}

onMounted(refresh);
</script>

<template>
  <section class="steam-storage-page page-enter" aria-labelledby="storage-heading">
    <header class="storage-hero">
      <div>
        <button class="storage-back-btn" type="button" @click="emit('back')"><ArrowLeft :size="15" />返回</button>
        <p class="eyebrow">本地磁盘管理</p>
        <h1 id="storage-heading">存储总览</h1>
        <p>按空间占用排序展示受管游戏、本体包与存档版本，点击任意游戏直接进入详情页管理。</p>
      </div>
      <button class="secondary-button" type="button" :disabled="loading" @click="refresh">
        <RefreshCw :size="15" :class="{ spin: loading }" />{{ loading ? "统计中" : "刷新统计" }}
      </button>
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
          <div><dt>跨游戏共享存档</dt><dd>{{ sizeLabel(overview.sharedSaveBytes) }}</dd></div>
          <div><dt>其他受管文件</dt><dd>{{ sizeLabel(overview.otherBytes) }}</dd></div>
        </dl>
      </section>

      <section class="storage-list-card">
        <div class="storage-list-header">
          <div>
            <h2>各游戏占用</h2>
            <p>按占用从大到小排列 · 点击游戏查看详情</p>
          </div>
          <div class="storage-legend-bar">
            <span v-for="category in categories" :key="category.key">
              <i :style="{ backgroundColor: category.color }"></i>{{ category.label }}
            </span>
          </div>
        </div>

        <p v-if="!rows.length" class="storage-footnote-text">游戏库还没有游戏。</p>
        <ul v-else class="storage-rows-list">
          <li v-for="row in rows" :key="row.gameUid">
            <button class="storage-row-btn" type="button" @click="emit('openGame', row.gameUid)">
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
              <ChevronRight :size="16" aria-hidden="true" />
            </button>
          </li>
        </ul>
      </section>

      <p class="storage-footnote-text">按游戏库中的文件大小统计，不含网盘文件和游戏库以外的原始存档。共享存档只计一次；「其他」包括封面、临时文件和无法归属的文件。</p>
    </template>
  </section>
</template>
