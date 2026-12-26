import { defineStore } from "pinia";
import { ref, computed } from "vue";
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

export type LibraryFilter = "all" | "playable" | "uninstalled" | "attention";
export type LibrarySort = "updated" | "name" | "playable";
export type MainNavView = "library" | "sync" | "settings";

export const useLibraryStore = defineStore("library", () => {
  const games = ref<GameListItem[]>([]);
  const activeView = ref<MainNavView>("library");
  const selectedGameId = ref<string | null>(null);
  const searchQuery = ref("");
  const filter = ref<LibraryFilter>("all");
  const sortBy = ref<LibrarySort>("updated");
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

  function toggleFilter(mode: Exclude<LibraryFilter, "all">) {
    filter.value = filter.value === mode ? "all" : mode;
  }

  const filteredGames = computed(() => {
    const q = searchQuery.value.trim().toLowerCase();
    const list = games.value.filter((g) => {
      if (q && !g.displayName.toLowerCase().includes(q) && !g.gameId.toLowerCase().includes(q)) {
        return false;
      }
      if (filter.value === "playable") return isPlayable(g);
      if (filter.value === "uninstalled") return isUninstalled(g);
      if (filter.value === "attention") return needsAttention(g);
      return true;
    });
    return [...list].sort((a, b) => {
      if (sortBy.value === "name") {
        return a.displayName.localeCompare(b.displayName);
      }
      if (sortBy.value === "playable") {
        const rank = (g: GameListItem) => (isPlayable(g) ? 0 : isUninstalled(g) ? 1 : 2);
        const diff = rank(a) - rank(b);
        if (diff !== 0) return diff;
        return b.updatedAt - a.updatedAt;
      }
      return b.updatedAt - a.updatedAt;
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
    loading,
    scanDialogOpen,
    pendingDroppedPaths,
    coversByGameId,
    coverPickerGameId,
    armedCapture,
    pendingCapturedCover,
    isCloudUninstalled,
    playableCount,
    uninstalledCount,
    attentionCount,
    toggleFilter,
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
