import { defineStore } from "pinia";
import { ref } from "vue";
import { bodyExtGetCachedStore, bodyExtListStore } from "../api/commands";
import type { CoverAssetView, StoreBodyCardView } from "../api/types";

export const useBodyStore = defineStore("bodyStore", () => {
  const cardsByRemote = ref<Record<string, StoreBodyCardView[]>>({});
  const loadingByRemote = ref<Record<string, boolean>>({});
  const refreshingByRemote = ref<Record<string, boolean>>({});
  const loadGenByRemote: Record<string, number> = {};

  function cardsForRemote(remoteId: string | null | undefined): StoreBodyCardView[] {
    if (!remoteId) return [];
    return cardsByRemote.value[remoteId] ?? [];
  }

  function isLoading(remoteId: string | null | undefined): boolean {
    if (!remoteId) return false;
    return Boolean(loadingByRemote.value[remoteId]);
  }

  function isRefreshing(remoteId: string | null | undefined): boolean {
    if (!remoteId) return false;
    return Boolean(refreshingByRemote.value[remoteId]);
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
      try {
        const cached = await bodyExtGetCachedStore(remoteId);
        if (loadGenByRemote[remoteId] === gen && cached.length > 0) {
          cardsByRemote.value = { ...cardsByRemote.value, [remoteId]: cached };
          loadingByRemote.value = { ...loadingByRemote.value, [remoteId]: false };
        }
      } catch {
        // 本地磁盘缓存不可用时直接降级走远端拉取
      }
    }

    refreshingByRemote.value = { ...refreshingByRemote.value, [remoteId]: true };
    try {
      const fresh = await bodyExtListStore(remoteId, opts?.forceRefresh ?? false);
      if (loadGenByRemote[remoteId] !== gen) {
        return cardsByRemote.value[remoteId] ?? [];
      }
      const existingCovers = new Map(
        (cardsByRemote.value[remoteId] ?? []).map((c) => [c.gameId, c.cover]),
      );
      const merged = fresh.map((card) =>
        card.cover ? card : { ...card, cover: existingCovers.get(card.gameId) ?? null },
      );
      cardsByRemote.value = { ...cardsByRemote.value, [remoteId]: merged };
      return merged;
    } finally {
      if (loadGenByRemote[remoteId] === gen) {
        loadingByRemote.value = { ...loadingByRemote.value, [remoteId]: false };
        refreshingByRemote.value = { ...refreshingByRemote.value, [remoteId]: false };
      }
    }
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
    cardsForRemote,
    isLoading,
    isRefreshing,
    loadStore,
    applyCoverUpdated,
  };
});
