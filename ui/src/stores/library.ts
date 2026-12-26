import { defineStore } from "pinia";
import { ref, computed, watch } from "vue";
import {
  libraryArmCoverCapture,
  libraryCaptureScreenFrame,
  libraryClearCover,
  libraryDiscardCoverCapture,
  libraryGetCover,
  libraryListGames,
  libraryMigrateToManaged,
  libraryProbePaths,
  libraryProbeSingle,
  libraryRegisterGames,
  libraryRenameGame,
  libraryScanDirectory,
  librarySetCoverClipboard,
  librarySetCoverDataUrl,
  librarySetCoverFile,
  librarySetCoverUrl,
  libraryUninstallManagedBody,
  libraryUpdateInstallRoot,
} from "../api/commands";
import type {
  CapturedScreenFrame,
  CoverAssetView,
  GameListItem,
  RegisterGameInput,
  ScannedGamePreview,
} from "../api/types";
import {
  activityTimestamp,
  addedTimestamp,
  compareGameNames,
  loadCollapsedSections,
  loadFavoriteIds,
  loadOverviewSort,
  saveCollapsedSections,
  saveFavoriteIds,
  saveOverviewSort,
  type OverviewSort,
  type RailSectionKey,
} from "../utils/librarySort";

export type LibraryFilter = "all" | "playable" | "uninstalled" | "attention";
export type LibrarySort = OverviewSort;
export type MainNavView = "library" | "sync" | "settings";

export interface RailSection {
  key: RailSectionKey;
  label: string;
  items: GameListItem[];
}

export const useLibraryStore = defineStore("library", () => {
  const games = ref<GameListItem[]>([]);
  const activeView = ref<MainNavView>("library");
  const selectedGameId = ref<string | null>(null);
  const searchQuery = ref("");
  const filter = ref<LibraryFilter>("playable");
  const sortBy = ref<LibrarySort>(loadOverviewSort());
  const favoriteGameIds = ref<string[]>(loadFavoriteIds());
  const collapsedSections = ref<RailSectionKey[]>(loadCollapsedSections());
  const loading = ref(false);
  const scanDialogOpen = ref(false);
  const pendingDroppedPaths = ref<string[]>([]);
  const coversByGameId = ref<Record<string, CoverAssetView | null>>({});
  const coverPickerGameId = ref<string | null>(null);
  const armedCapture = ref<{ captureId: string; gameId: string; shortcut: string } | null>(null);
  const pendingCapturedCover = ref<{
    captureId: string;
    gameId: string;
    frame: CapturedScreenFrame;
  } | null>(null);
  let gamesLoadGen = 0;
  const coverLoadGenByGame: Record<string, number> = {};

  function setCachedCover(gameId: string, view: CoverAssetView | null) {
    coverLoadGenByGame[gameId] = (coverLoadGenByGame[gameId] ?? 0) + 1;
    coversByGameId.value = { ...coversByGameId.value, [gameId]: view };
  }

  // 区分「云端归档/尚未在本机安装的占位项」vs「原本已安装但磁盘目录意外失联」
  function isCloudUninstalled(g: GameListItem): boolean {
    return (
      g.localBodyPresent === false &&
      (g.platformSource === "managed_body" || !g.installRoot.trim())
    );
  }

  // 三态严格互斥且完备划分（可启动 + 未安装 + 待处理 = 全部）：
  // 1. 待处理：存在云端冲突、待审 L3 建议、原本已装的非托管路径失联，或已安装但尚无保护规则
  function needsAttention(g: GameListItem): boolean {
    return (
      g.hasConflictBranch ||
      g.pendingSuggestionCount > 0 ||
      (g.localBodyPresent === false && !isCloudUninstalled(g)) ||
      (g.localBodyPresent !== false && !g.hasActiveRule)
    );
  }

  // 2. 未安装：云端归档占位（含已卸载的托管单机，以及新机同步下来的未装 Steam/外部游戏）
  function isUninstalled(g: GameListItem): boolean {
    return !needsAttention(g) && isCloudUninstalled(g);
  }

  // 3. 可启动：本体就绪、规则已保护且无任何待处理异常，随时可直接启动游玩
  function isPlayable(g: GameListItem): boolean {
    return !needsAttention(g) && !isUninstalled(g);
  }

  const playableCount = computed(() => games.value.filter(isPlayable).length);
  const uninstalledCount = computed(() => games.value.filter(isUninstalled).length);
  const attentionCount = computed(() => games.value.filter(needsAttention).length);

  watch(sortBy, (next) => saveOverviewSort(next));

  const favoriteSet = computed(() => new Set(favoriteGameIds.value));

  function isFavorite(gameId: string): boolean {
    return favoriteSet.value.has(gameId);
  }

  function toggleFavorite(gameId: string) {
    const next = favoriteSet.value.has(gameId)
      ? favoriteGameIds.value.filter((id) => id !== gameId)
      : [...favoriteGameIds.value, gameId];
    favoriteGameIds.value = next;
    saveFavoriteIds(next);
  }

  function isSectionCollapsed(key: RailSectionKey): boolean {
    return collapsedSections.value.includes(key);
  }

  function toggleSectionCollapsed(key: RailSectionKey) {
    const next = collapsedSections.value.includes(key)
      ? collapsedSections.value.filter((k) => k !== key)
      : [...collapsedSections.value, key];
    collapsedSections.value = next;
    saveCollapsedSections(next);
  }

  function toggleFilter(mode: Exclude<LibraryFilter, "all">) {
    filter.value = filter.value === mode ? "all" : mode;
  }

  const searchMatchedGames = computed(() => {
    const q = searchQuery.value.trim().toLowerCase();
    if (!q) return games.value;
    return games.value.filter(
      (g) => g.displayName.toLowerCase().includes(q) || g.gameId.toLowerCase().includes(q),
    );
  });

  // 侧栏专用分组：默认按「收藏 → 待处理 → 可启动 → 未安装」清爽分组，组内严格中英文拼音 A–Z 稳定排序（绝不乱跳）
  const railSections = computed<RailSection[]>(() => {
    const base = searchMatchedGames.value;
    if (filter.value !== "all") {
      const scoped = base.filter((g) => {
        if (filter.value === "playable") return isPlayable(g);
        if (filter.value === "uninstalled") return isUninstalled(g);
        return needsAttention(g);
      });
      const sorted = [...scoped].sort((a, b) => {
        const favDiff = (isFavorite(a.gameId) ? 0 : 1) - (isFavorite(b.gameId) ? 0 : 1);
        return favDiff !== 0 ? favDiff : compareGameNames(a, b);
      });
      const label =
        filter.value === "playable" ? "可启动" : filter.value === "uninstalled" ? "未安装" : "待处理";
      return sorted.length ? [{ key: filter.value, label, items: sorted }] : [];
    }

    const favs: GameListItem[] = [];
    const attention: GameListItem[] = [];
    const playable: GameListItem[] = [];
    const uninstalled: GameListItem[] = [];
    for (const g of base) {
      if (isFavorite(g.gameId)) {
        favs.push(g);
      } else if (needsAttention(g)) {
        attention.push(g);
      } else if (isPlayable(g)) {
        playable.push(g);
      } else {
        uninstalled.push(g);
      }
    }
    const sections: RailSection[] = [];
    if (favs.length) {
      sections.push({ key: "favorites", label: "收藏", items: favs.sort(compareGameNames) });
    }
    if (attention.length) {
      sections.push({ key: "attention", label: "待处理", items: attention.sort(compareGameNames) });
    }
    if (playable.length) {
      sections.push({ key: "playable", label: "可启动", items: playable.sort(compareGameNames) });
    }
    if (uninstalled.length) {
      sections.push({
        key: "uninstalled",
        label: "未安装",
        items: uninstalled.sort(compareGameNames),
      });
    }
    return sections;
  });

  // 总览封面墙专用排序（与侧栏解耦）：
  // 1. 「未安装」云端归档游戏默认沉底（所有排序模式下均排在已安装游戏之后）
  // 2. 收藏 ⭐ 在各自区域内置顶
  // 3. 随后按用户持久化选择的维度排序
  const filteredGames = computed(() => {
    const scoped = searchMatchedGames.value.filter((g) => {
      if (filter.value === "playable") return isPlayable(g);
      if (filter.value === "uninstalled") return isUninstalled(g);
      if (filter.value === "attention") return needsAttention(g);
      return true;
    });
    return [...scoped].sort((a, b) => {
      const uninstalledDiff = (isUninstalled(a) ? 1 : 0) - (isUninstalled(b) ? 1 : 0);
      if (uninstalledDiff !== 0) return uninstalledDiff;
      const favDiff = (isFavorite(a.gameId) ? 0 : 1) - (isFavorite(b.gameId) ? 0 : 1);
      if (favDiff !== 0) return favDiff;
      if (sortBy.value === "name") {
        return compareGameNames(a, b);
      }
      if (sortBy.value === "added") {
        return addedTimestamp(b) - addedTimestamp(a) || compareGameNames(a, b);
      }
      if (sortBy.value === "playable") {
        const rank = (g: GameListItem) => (isPlayable(g) ? 0 : needsAttention(g) ? 1 : 2);
        return rank(a) - rank(b) || compareGameNames(a, b);
      }
      // activity：按真实快照/游玩活跃时间倒序，绝不因改名或重装乱跳
      return activityTimestamp(b) - activityTimestamp(a) || compareGameNames(a, b);
    });
  });

  const selectedGame = computed(
    () => games.value.find((g) => g.gameId === selectedGameId.value) ?? null,
  );

  async function loadCover(gameId: string, force = false) {
    if (!force && gameId in coversByGameId.value) return coversByGameId.value[gameId];
    const gen = (coverLoadGenByGame[gameId] ?? 0) + 1;
    coverLoadGenByGame[gameId] = gen;
    try {
      const cover = await libraryGetCover(gameId);
      if (coverLoadGenByGame[gameId] !== gen) return coversByGameId.value[gameId] ?? null;
      coversByGameId.value = { ...coversByGameId.value, [gameId]: cover };
      return cover;
    } catch {
      if (coverLoadGenByGame[gameId] === gen) {
        coversByGameId.value = { ...coversByGameId.value, [gameId]: null };
      }
      return null;
    }
  }

  function openCoverPicker(gameId: string) {
    coverPickerGameId.value = gameId;
  }

  function closeCoverPicker() {
    coverPickerGameId.value = null;
  }

  async function setCoverFile(gameId: string, filePath: string) {
    const view = await librarySetCoverFile(gameId, filePath);
    setCachedCover(gameId, view);
    return view;
  }

  async function setCoverUrl(gameId: string, imageUrl: string) {
    const view = await librarySetCoverUrl(gameId, imageUrl);
    setCachedCover(gameId, view);
    return view;
  }

  async function setCoverClipboard(gameId: string) {
    const view = await librarySetCoverClipboard(gameId);
    setCachedCover(gameId, view);
    return view;
  }

  async function setCoverDataUrl(gameId: string, dataUrl: string) {
    const view = await librarySetCoverDataUrl(gameId, dataUrl);
    setCachedCover(gameId, view);
    return view;
  }

  async function captureScreenFrame(delayMs?: number) {
    return libraryCaptureScreenFrame(delayMs);
  }

  async function armCoverCapture(gameId: string) {
    const view = await libraryArmCoverCapture(gameId);
    armedCapture.value = {
      captureId: view.captureId,
      gameId,
      shortcut: view.shortcut,
    };
    return view;
  }

  async function discardCoverCapture() {
    const current = armedCapture.value;
    armedCapture.value = null;
    if (current) {
      await libraryDiscardCoverCapture(current.captureId).catch(() => {});
    }
  }

  function openCropperWithFrame(gameId: string, frame: CapturedScreenFrame, captureId = "manual") {
    pendingCapturedCover.value = { captureId, gameId, frame };
  }

  function clearPendingCapturedCover() {
    pendingCapturedCover.value = null;
  }

  function handleCoverCaptureReady(payload: {
    captureId: string;
    gameId: string;
    dataUrl: string;
    width: number;
    height: number;
  }) {
    armedCapture.value = null;
    selectGame(payload.gameId);
    pendingCapturedCover.value = {
      captureId: payload.captureId,
      gameId: payload.gameId,
      frame: {
        dataUrl: payload.dataUrl,
        width: payload.width,
        height: payload.height,
      },
    };
  }

  function handleCoverCaptureFailed(payload: { captureId: string; stillArmed?: boolean }) {
    if (payload.stillArmed) return;
    if (armedCapture.value?.captureId === payload.captureId) {
      armedCapture.value = null;
    }
  }

  async function clearCover(gameId: string) {
    const fallback = await libraryClearCover(gameId);
    setCachedCover(gameId, fallback);
    return fallback;
  }

  async function loadGames() {
    const gen = ++gamesLoadGen;
    loading.value = true;
    try {
      const list = await libraryListGames();
      if (gen !== gamesLoadGen) return;
      games.value = list;
      if (selectedGameId.value && !games.value.some((g) => g.gameId === selectedGameId.value)) {
        selectedGameId.value = null;
      }
      for (const g of games.value) {
        if (!(g.gameId in coversByGameId.value)) {
          void loadCover(g.gameId);
        }
      }
    } finally {
      if (gen === gamesLoadGen) {
        loading.value = false;
      }
    }
  }

  function selectGame(gameId: string | null) {
    selectedGameId.value = gameId;
    activeView.value = "library";
  }

  function setView(view: MainNavView) {
    activeView.value = view;
  }

  async function scanDirectory(dir: string): Promise<ScannedGamePreview[]> {
    return libraryScanDirectory(dir);
  }

  async function probeSingle(target: string): Promise<ScannedGamePreview> {
    return libraryProbeSingle(target);
  }

  async function probePaths(paths: string[]): Promise<ScannedGamePreview[]> {
    return libraryProbePaths(paths);
  }

  function openDialogWithDroppedPaths(paths: string[]) {
    const valid = paths.map((p) => p.trim()).filter(Boolean);
    if (!valid.length) return;
    pendingDroppedPaths.value = valid;
    scanDialogOpen.value = true;
  }

  function consumeDroppedPaths(): string[] {
    const items = pendingDroppedPaths.value;
    pendingDroppedPaths.value = [];
    return items;
  }

  async function registerGamesBatch(items: RegisterGameInput[]) {
    const created = await libraryRegisterGames(items);
    await loadGames();
    if (created.length === 1) {
      selectGame(created[0].game_id);
    }
    return created;
  }

  async function rebindInstallRoot(gameId: string, newRoot: string) {
    await libraryUpdateInstallRoot(gameId, newRoot);
    await loadGames();
  }

  async function renameGame(gameId: string, displayName: string) {
    const updated = await libraryRenameGame(gameId, displayName);
    await loadGames();
    return updated;
  }

  async function migrateToManaged(gameId: string) {
    const updated = await libraryMigrateToManaged(gameId);
    await loadGames();
    return updated;
  }

  async function uninstallManagedBody(gameId: string) {
    const report = await libraryUninstallManagedBody(gameId);
    await loadGames();
    return report;
  }

  function markConflict(gameId: string, hasConflict: boolean) {
    const item = games.value.find((g) => g.gameId === gameId);
    if (item) item.hasConflictBranch = hasConflict;
  }

  function bumpSuggestion(gameId: string) {
    const item = games.value.find((g) => g.gameId === gameId);
    if (item) item.pendingSuggestionCount += 1;
  }

  return {
    games,
    activeView,
    selectedGameId,
    searchQuery,
    filter,
    sortBy,
    favoriteGameIds,
    collapsedSections,
    loading,
    scanDialogOpen,
    pendingDroppedPaths,
    coversByGameId,
    coverPickerGameId,
    armedCapture,
    pendingCapturedCover,
    isCloudUninstalled,
    isUninstalled,
    playableCount,
    uninstalledCount,
    attentionCount,
    isFavorite,
    toggleFavorite,
    isSectionCollapsed,
    toggleSectionCollapsed,
    toggleFilter,
    railSections,
    filteredGames,
    selectedGame,
    loadGames,
    loadCover,
    setCachedCover,
    openCoverPicker,
    closeCoverPicker,
    setCoverFile,
    setCoverUrl,
    setCoverClipboard,
    setCoverDataUrl,
    captureScreenFrame,
    armCoverCapture,
    discardCoverCapture,
    openCropperWithFrame,
    clearPendingCapturedCover,
    handleCoverCaptureReady,
    handleCoverCaptureFailed,
    clearCover,
    selectGame,
    setView,
    scanDirectory,
    probeSingle,
    probePaths,
    openDialogWithDroppedPaths,
    consumeDroppedPaths,
    registerGamesBatch,
    renameGame,
    rebindInstallRoot,
    migrateToManaged,
    uninstallManagedBody,
    markConflict,
    bumpSuggestion,
  };
});
