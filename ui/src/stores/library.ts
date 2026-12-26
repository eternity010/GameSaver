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

export type LibraryFilter = "all" | "guarded" | "attention";
export type MainNavView = "library" | "sync" | "settings" | "body_ext";

export const useLibraryStore = defineStore("library", () => {
  const games = ref<GameListItem[]>([]);
  const activeView = ref<MainNavView>("library");
  const selectedGameId = ref<string | null>(null);
  const searchQuery = ref("");
  const filter = ref<LibraryFilter>("all");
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

  // 托管单机主动卸载 = 健康的云端归档态（不计入「需处理」）；原地游戏目录失联 = 意外缺失（计入「需处理」）
  function isArchivedUninstalled(g: GameListItem): boolean {
    return g.localBodyPresent === false && g.platformSource === "managed_body";
  }

  function isMissingPathAttention(g: GameListItem): boolean {
    return g.localBodyPresent === false && g.platformSource !== "managed_body";
  }

  function needsAttention(g: GameListItem): boolean {
    return (
      g.hasConflictBranch ||
      g.pendingSuggestionCount > 0 ||
      isMissingPathAttention(g) ||
      (!g.hasActiveRule && !isArchivedUninstalled(g))
    );
  }

  const attentionCount = computed(() => games.value.filter(needsAttention).length);

  const guardedCount = computed(
    () => games.value.filter((g) => g.hasActiveRule && g.localBodyPresent !== false).length,
  );

  const filteredGames = computed(() => {
    const q = searchQuery.value.trim().toLowerCase();
    return games.value.filter((g) => {
      if (q && !g.displayName.toLowerCase().includes(q) && !g.gameId.toLowerCase().includes(q)) {
        return false;
      }
      if (filter.value === "guarded") return g.hasActiveRule && g.localBodyPresent !== false;
      if (filter.value === "attention") return needsAttention(g);
      return true;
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
    loading,
    scanDialogOpen,
    pendingDroppedPaths,
    coversByGameId,
    coverPickerGameId,
    armedCapture,
    pendingCapturedCover,
    attentionCount,
    guardedCount,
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
