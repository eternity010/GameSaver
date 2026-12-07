import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  getCachedCloudSaveOverview,
  getCachedSettingsSnapshot,
  getCachedStorageOverview,
  getCloudCacheEpoch,
  getStorageCacheEpoch,
  invalidateCloudCaches,
  invalidateCloudSaveOverview,
  invalidateLocalStorageCaches,
  rememberCloudSaveOverview,
  rememberSettingsSnapshot,
  rememberStorageOverview,
  resetViewCachesForTest,
} from "./cacheControl";
import type { CloudSaveOverview } from "./domain/game";

function makeCloudOverview(syncState = "synced"): CloudSaveOverview {
  return {
    status: {
      autoSyncSave: true,
      localVersionCount: 1,
      cloudVersionCount: 1,
      syncState,
      warnings: [],
    },
    versions: [],
  };
}

describe("cacheControl", () => {
  beforeEach(() => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date("2026-12-07T00:00:00Z"));
    resetViewCachesForTest();
  });

  afterEach(() => {
    resetViewCachesForTest();
    vi.useRealTimers();
  });

  it("tracks storage overview freshness by TTL and local epoch", () => {
    const overview = {
      libraryRoot: "E:\\Games",
      totalBytes: 1024,
      freeBytes: 10_000,
      sharedSaveBytes: 256,
      otherBytes: 0,
      games: [],
    };
    rememberStorageOverview(overview, "2026-12-07 08:00");
    expect(getCachedStorageOverview()?.stale).toBe(false);

    vi.advanceTimersByTime(19_999);
    expect(getCachedStorageOverview()?.stale).toBe(false);

    vi.advanceTimersByTime(1);
    expect(getCachedStorageOverview()?.stale).toBe(true);

    rememberStorageOverview(overview, "2026-12-07 08:01");
    expect(getCachedStorageOverview()?.stale).toBe(false);

    invalidateLocalStorageCaches();
    expect(getCachedStorageOverview()?.stale).toBe(true);
  });

  it("invalidates settings library and cloud slices independently and clears on account change", () => {
    rememberSettingsSnapshot(
      {
        config: {
          configured: true,
          appKey: "k",
          secretKeyConfigured: true,
          autoUploadBody: false,
          autoSyncSave: true,
          cloudSaveKeepLimit: 10,
          checkCloudSaveOnLaunch: true,
        },
        quota: { total: 100, used: 20, free: 80, expiresSoon: false },
      },
      { refreshAll: true },
    );

    expect(getCachedSettingsSnapshot()).toMatchObject({
      staleAll: false,
      staleLibrary: false,
      staleCloud: false,
    });

    invalidateLocalStorageCaches();
    expect(getCachedSettingsSnapshot()).toMatchObject({
      staleLibrary: true,
      staleCloud: false,
    });

    invalidateCloudCaches();
    expect(getCachedSettingsSnapshot()).toMatchObject({
      staleLibrary: true,
      staleCloud: true,
    });

    invalidateCloudCaches({ accountChanged: true });
    expect(getCachedSettingsSnapshot()).toBeNull();
  });

  it("invalidates cloud save overview on either local or cloud epoch changes and caps LRU size at 50", () => {
    const startStorage = getStorageCacheEpoch();
    const startCloud = getCloudCacheEpoch();
    rememberCloudSaveOverview("g1", makeCloudOverview("synced"), startStorage, startCloud);
    expect(getCachedCloudSaveOverview("g1")?.stale).toBe(false);

    invalidateLocalStorageCaches();
    expect(getCachedCloudSaveOverview("g1")?.stale).toBe(true);

    rememberCloudSaveOverview("g1", makeCloudOverview("local_ahead"));
    expect(getCachedCloudSaveOverview("g1")?.stale).toBe(false);

    invalidateCloudCaches();
    expect(getCachedCloudSaveOverview("g1")?.stale).toBe(true);

    invalidateCloudSaveOverview("g1");
    expect(getCachedCloudSaveOverview("g1")).toBeNull();

    for (let i = 0; i < 55; i++) {
      rememberCloudSaveOverview(`game-${i}`, makeCloudOverview());
    }
    expect(getCachedCloudSaveOverview("game-0")).toBeNull();
    expect(getCachedCloudSaveOverview("game-4")).toBeNull();
    expect(getCachedCloudSaveOverview("game-5")).not.toBeNull();
    expect(getCachedCloudSaveOverview("game-54")).not.toBeNull();

    invalidateCloudCaches({ accountChanged: true });
    expect(getCachedCloudSaveOverview("game-54")).toBeNull();
  });
});
