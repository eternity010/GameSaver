import type { GameListItem } from "../api/types";

export type OverviewSort = "activity" | "name" | "added" | "playable";
export type RailSectionKey = "favorites" | "attention" | "playable" | "uninstalled";

const FAVORITES_KEY = "gamesaver.v2.favoriteGameIds";
const OVERVIEW_SORT_KEY = "gamesaver.v2.overviewSort";
const COLLAPSED_SECTIONS_KEY = "gamesaver.v2.collapsedRailSections";

const ZH_COLLATOR = new Intl.Collator("zh-CN", {
  numeric: true,
  sensitivity: "base",
});

/** 稳定、自然的中英文拼音 A–Z 名称比较器（数字按数值序，大小写不敏感） */
export function compareGameNames(a: GameListItem, b: GameListItem): number {
  return ZH_COLLATOR.compare(a.displayName, b.displayName) || a.gameId.localeCompare(b.gameId);
}

export function activityTimestamp(g: GameListItem): number {
  return g.lastActivityAt ?? g.updatedAt ?? 0;
}

export function addedTimestamp(g: GameListItem): number {
  return g.createdAt ?? g.updatedAt ?? 0;
}

export function loadFavoriteIds(): string[] {
  try {
    const raw = localStorage.getItem(FAVORITES_KEY);
    if (!raw) return [];
    const parsed = JSON.parse(raw);
    return Array.isArray(parsed) ? parsed.filter((x): x is string => typeof x === "string") : [];
  } catch {
    return [];
  }
}

export function saveFavoriteIds(ids: string[]) {
  try {
    localStorage.setItem(FAVORITES_KEY, JSON.stringify(ids));
  } catch {
    // ignore storage errors in restricted environments
  }
}

export function loadOverviewSort(): OverviewSort {
  try {
    const raw = localStorage.getItem(OVERVIEW_SORT_KEY);
    if (raw === "activity" || raw === "name" || raw === "added" || raw === "playable") {
      return raw;
    }
  } catch {
    // ignore
  }
  return "activity";
}

export function saveOverviewSort(sort: OverviewSort) {
  try {
    localStorage.setItem(OVERVIEW_SORT_KEY, sort);
  } catch {
    // ignore
  }
}

export function loadCollapsedSections(): RailSectionKey[] {
  try {
    const raw = localStorage.getItem(COLLAPSED_SECTIONS_KEY);
    if (!raw) return [];
    const parsed = JSON.parse(raw);
    return Array.isArray(parsed)
      ? parsed.filter(
          (x): x is RailSectionKey =>
            x === "favorites" || x === "attention" || x === "playable" || x === "uninstalled",
        )
      : [];
  } catch {
    return [];
  }
}

export function saveCollapsedSections(keys: RailSectionKey[]) {
  try {
    localStorage.setItem(COLLAPSED_SECTIONS_KEY, JSON.stringify(keys));
  } catch {
    // ignore
  }
}
