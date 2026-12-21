import { defineStore } from "pinia";
import { ref, computed } from "vue";
import {
  libraryCaptureScreenFrame,
  libraryClearCover,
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

  const attentionCount = computed(
    () =>
      games.value.filter(
        (g) => g.hasConflictBranch || g.pendingSuggestionCount > 0 || !g.hasActiveRule,
      ).length,
  );

  const guardedCount = computed(() => games.value.filter((g) => g.hasActiveRule).length);

  const filteredGames = computed(() => {
    const q = searchQuery.value.trim().toLowerCase();
    return games.value.filter((g) => {
      if (q && !g.displayName.toLowerCase().includes(q) && !g.gameId.toLowerCase().includes(q)) {
        return false;
      }
      if (filter.value === "guarded") return g.hasActiveRule;
      if (filter.value === "attention") {
        return g.hasConflictBranch || g.pendingSuggestionCount > 0 || !g.hasActiveRule;
      }
      return true;
    });
  });

  const selectedGame = computed(
    () => games.value.find((g) => g.gameId === selectedGameId.value) ?? null,
  );

  async function loadCover(gameId: string, force = false) {
    if (!force && gameId in coversByGameId.value) return coversByGameId.value[gameId];
    try {
      const cover = await libraryGetCover(gameId);
      coversByGameId.value = { ...coversByGameId.value, [gameId]: cover };
      return cover;
    } catch {
      coversByGameId.value = { ...coversByGameId.value, [gameId]: null };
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
    coversByGameId.value = { ...coversByGameId.value, [gameId]: view };
    return view;
  }

  async function setCoverUrl(gameId: string, imageUrl: string) {
    const view = await librarySetCoverUrl(gameId, imageUrl);
    coversByGameId.value = { ...coversByGameId.value, [gameId]: view };
    return view;
  }

  async function setCoverClipboard(gameId: string) {
    const view = await librarySetCoverClipboard(gameId);
    coversByGameId.value = { ...coversByGameId.value, [gameId]: view };
    return view;
  }

  async function setCoverDataUrl(gameId: string, dataUrl: string) {
    const view = await librarySetCoverDataUrl(gameId, dataUrl);
    coversByGameId.value = { ...coversByGameId.value, [gameId]: view };
    return view;
  }

  async function captureScreenFrame(delayMs?: number) {
    return libraryCaptureScreenFrame(delayMs);
  }

  async function clearCover(gameId: string) {
    const fallback = await libraryClearCover(gameId);
    coversByGameId.value = { ...coversByGameId.value, [gameId]: fallback };
    return fallback;
  }

  async function loadGames() {
    loading.value = true;
    try {
      games.value = await libraryListGames();
      if (selectedGameId.value && !games.value.some((g) => g.gameId === selectedGameId.value)) {
        selectedGameId.value = null;
      }
      for (const g of games.value) {
        if (!(g.gameId in coversByGameId.value)) {
          void loadCover(g.gameId);
        }
      }
    } finally {
      loading.value = false;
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
    attentionCount,
    guardedCount,
    filteredGames,
    selectedGame,
    loadGames,
    loadCover,
    openCoverPicker,
    closeCoverPicker,
    setCoverFile,
    setCoverUrl,
    setCoverClipboard,
    setCoverDataUrl,
    captureScreenFrame,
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
