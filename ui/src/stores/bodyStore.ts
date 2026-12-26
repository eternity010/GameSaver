import { defineStore } from "pinia";
import { ref } from "vue";
import {
  bodyExtGetCachedStore,
  bodyExtListStore,
  syncHydrateCloudLibrary,
} from "../api/commands";
import type { CloudHydrateReport, CoverAssetView, StoreBodyCardView } from "../api/types";

export const useBodyStore = defineStore("bodyStore", () => {
  const cardsByRemote = ref<Record<string, StoreBodyCardView[]>>({});
  const loadingByRemote = ref<Record<string, boolean>>({});
  const refreshingByRemote = ref<Record<string, boolean>>({});
  const hydratingByRemote = ref<Record<string, boolean>>({});
  const lastHydrateByRemote = ref<Record<string, CloudHydrateReport | null>>({});
  const loadGenByRemote: Record<string, number> = {};

  function cardsForRemote(remoteId: string | null | undefined): StoreBodyCardView[] {
    if (!remoteId) return [];
    return cardsByRemote.value[remoteId] ?? [];
  }

  function cardForGame(
    remoteId: string | null | undefined,
    gameId: string | null | undefined,
  ): StoreBodyCardView | null {
    if (!remoteId || !gameId) return null;
    return cardsForRemote(remoteId).find((c) => c.gameId === gameId) ?? null;
  }

  function totalCloudBytes(remoteId: string | null | undefined): number {
    return cardsForRemote(remoteId).reduce(
      (sum, c) => sum + c.versions.reduce((s, v) => s + v.archive_bytes, 0),
      0,
    );
  }

  function isLoading(remoteId: string | null | undefined): boolean {
    if (!remoteId) return false;
    return Boolean(loadingByRemote.value[remoteId]);
  }

  function isRefreshing(remoteId: string | null | undefined): boolean {
    if (!remoteId) return false;
    return Boolean(refreshingByRemote.value[remoteId]);
  }

  function isHydrating(remoteId: string | null | undefined): boolean {
    if (!remoteId) return false;
    return Boolean(hydratingByRemote.value[remoteId]);
  }

  function mergeCardsPreservingCovers(remoteId: string, fresh: StoreBodyCardView[]) {
    const existingCovers = new Map(
      (cardsByRemote.value[remoteId] ?? []).map((c) => [c.gameId, c.cover]),
    );
    const merged = fresh.map((card) =>
      card.cover ? card : { ...card, cover: existingCovers.get(card.gameId) ?? null },
    );
    cardsByRemote.value = { ...cardsByRemote.value, [remoteId]: merged };
    return merged;
  }

  async function hydrateFromDiskCache(remoteId: string): Promise<StoreBodyCardView[]> {
    if ((cardsByRemote.value[remoteId]?.length ?? 0) > 0) {
      return cardsByRemote.value[remoteId];
    }
    try {
      const cached = await bodyExtGetCachedStore(remoteId);
      if (cached.length > 0 && (cardsByRemote.value[remoteId]?.length ?? 0) === 0) {
        cardsByRemote.value = { ...cardsByRemote.value, [remoteId]: cached };
      }
      return cached;
    } catch {
      return [];
    }
  }

  async function hydrateCloudLibrary(
    remoteId: string,
    opts?: { forceRefreshBodies?: boolean },
  ): Promise<CloudHydrateReport> {
    await hydrateFromDiskCache(remoteId);
    hydratingByRemote.value = { ...hydratingByRemote.value, [remoteId]: true };
    refreshingByRemote.value = { ...refreshingByRemote.value, [remoteId]: true };
    try {
      const report = await syncHydrateCloudLibrary(remoteId, opts?.forceRefreshBodies ?? false);
      mergeCardsPreservingCovers(remoteId, report.storeCards);
      lastHydrateByRemote.value = { ...lastHydrateByRemote.value, [remoteId]: report };
      return report;
    } finally {
      hydratingByRemote.value = { ...hydratingByRemote.value, [remoteId]: false };
      refreshingByRemote.value = { ...refreshingByRemote.value, [remoteId]: false };
    }
  }

  async function loadStore(
    remoteId: string,
    opts?: { forceRefresh?: boolean },
  ): Promise<StoreBodyCardView[]> {
    const gen = (loadGenByRemote[remoteId] ?? 0) + 1;
    loadGenByRemote[remoteId] = gen;

    const hasMemoryCards = (cardsByRemote.value[remoteId]?.length ?? 0) > 0;
    if (!hasMemoryCards) {
      loadingByRemote.value = { ...loadingByRemote.value, [remoteId]: true };
      const cached = await hydrateFromDiskCache(remoteId);
      if (loadGenByRemote[remoteId] === gen && cached.length > 0) {
        loadingByRemote.value = { ...loadingByRemote.value, [remoteId]: false };
      }
    }

    refreshingByRemote.value = { ...refreshingByRemote.value, [remoteId]: true };
    try {
      const fresh = await bodyExtListStore(remoteId, opts?.forceRefresh ?? false);
      if (loadGenByRemote[remoteId] !== gen) {
        return cardsByRemote.value[remoteId] ?? [];
      }
      return mergeCardsPreservingCovers(remoteId, fresh);
    } finally {
      if (loadGenByRemote[remoteId] === gen) {
        loadingByRemote.value = { ...loadingByRemote.value, [remoteId]: false };
        refreshingByRemote.value = { ...refreshingByRemote.value, [remoteId]: false };
      }
    }
  }

  function removeVersionLocally(remoteId: string, gameId: string, versionId: string) {
    const list = cardsByRemote.value[remoteId];
    if (!list) return;
    const next: StoreBodyCardView[] = [];
    for (const card of list) {
      if (card.gameId !== gameId) {
        next.push(card);
        continue;
      }
      const versions = card.versions.filter((v) => v.version_id !== versionId);
      if (!versions.length) continue;
      const latest = versions[0];
      next.push({
        ...card,
        versions,
        versionCount: versions.length,
        latestVersionId: latest.version_id,
        latestArchiveBytes: latest.archive_bytes,
        latestTotalRawBytes: latest.total_raw_bytes,
        latestFileCount: latest.file_count,
        latestCreatedAt: latest.created_at,
      });
    }
    cardsByRemote.value = { ...cardsByRemote.value, [remoteId]: next };
  }

  function applyCoverUpdated(gameId: string, cover: CoverAssetView) {
    const next: Record<string, StoreBodyCardView[]> = {};
    let changed = false;
    for (const [remoteId, list] of Object.entries(cardsByRemote.value)) {
      let listChanged = false;
      const updated = list.map((card) => {
        if (card.gameId !== gameId) return card;
        listChanged = true;
        changed = true;
        return { ...card, cover };
      });
      next[remoteId] = listChanged ? updated : list;
    }
    if (changed) {
      cardsByRemote.value = next;
    }
  }

  return {
    cardsByRemote,
    loadingByRemote,
    refreshingByRemote,
    hydratingByRemote,
    lastHydrateByRemote,
    cardsForRemote,
    cardForGame,
    totalCloudBytes,
    isLoading,
    isRefreshing,
    isHydrating,
    hydrateFromDiskCache,
    hydrateCloudLibrary,
    loadStore,
    removeVersionLocally,
    applyCoverUpdated,
  };
});
