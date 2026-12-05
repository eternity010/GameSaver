import {
  clearCloudGameCoverCache,
  type BaiduConfigView,
  type BaiduQuota,
  type BaiduStatus,
  type CloudAccountStatus,
  type LibrarySettings,
  type LibraryStorageOverview,
} from "./api";
import type { CloudSaveOverview } from "./domain/game";

export interface SettingsSnapshot {
  config: BaiduConfigView | null;
  status: BaiduStatus | null;
  library: LibrarySettings | null;
  quota: BaiduQuota | null;
  cloudAccount: CloudAccountStatus | null;
}

interface StorageCacheEntry {
  data: LibraryStorageOverview;
  measuredAt: string;
  fetchedAt: number;
  epoch: number;
}

interface SettingsCacheEntry {
  data: SettingsSnapshot;
  updatedAt: number;
  libraryEpoch: number;
  cloudEpoch: number;
}

interface CloudSaveCacheEntry {
  data: CloudSaveOverview;
  fetchedAt: number;
  storageEpoch: number;
  cloudEpoch: number;
}

const STORAGE_OVERVIEW_FRESH_MS = 20_000;
const SETTINGS_CACHE_TTL_MS = 60_000;
const CLOUD_SAVE_OVERVIEW_TTL_MS = 60_000;
const MAX_CLOUD_SAVE_CACHE = 50;

let storageCacheEpoch = 0;
let cloudCacheEpoch = 0;
let storageCache: StorageCacheEntry | null = null;
let settingsCache: SettingsCacheEntry | null = null;
const cloudSaveCache = new Map<string, CloudSaveCacheEntry>();

export function getStorageCacheEpoch(): number {
  return storageCacheEpoch;
}

export function getCloudCacheEpoch(): number {
  return cloudCacheEpoch;
}

/**
 * 读取存储总览缓存。
 *
 * 即使缓存已过期或被跨页失效，仍返回上次快照并标记 `stale = true`，
 * 让存储页 0ms 秒出旧数据并在后台静默重扫（SWR），不再闪回全屏加载。
 */
export function getCachedStorageOverview(): {
  data: LibraryStorageOverview;
  measuredAt: string;
  stale: boolean;
} | null {
  if (!storageCache) return null;
  const expired = Date.now() - storageCache.fetchedAt >= STORAGE_OVERVIEW_FRESH_MS;
  const invalidated = storageCache.epoch !== storageCacheEpoch;
  return {
    data: storageCache.data,
    measuredAt: storageCache.measuredAt,
    stale: expired || invalidated,
  };
}

export function rememberStorageOverview(
  data: LibraryStorageOverview,
  measuredAt: string,
  startedEpoch = storageCacheEpoch,
): void {
  storageCache = {
    data,
    measuredAt,
    fetchedAt: Date.now(),
    epoch: startedEpoch,
  };
}

/**
 * 读取设置页缓存，并按分片告知「本地库统计」「云端配额/档案」「整份配置」各自是否需要后台刷新。
 */
export function getCachedSettingsSnapshot(): {
  data: SettingsSnapshot;
  staleAll: boolean;
  staleLibrary: boolean;
  staleCloud: boolean;
} | null {
  if (!settingsCache) return null;
  const expired = Date.now() - settingsCache.updatedAt >= SETTINGS_CACHE_TTL_MS;
  return {
    data: settingsCache.data,
    staleAll: expired,
    staleLibrary: expired || settingsCache.libraryEpoch !== storageCacheEpoch,
    staleCloud: expired || settingsCache.cloudEpoch !== cloudCacheEpoch,
  };
}

export function rememberSettingsSnapshot(
  patch: Partial<SettingsSnapshot>,
  options?: {
    refreshAll?: boolean;
    libraryEpoch?: number;
    cloudEpoch?: number;
  },
): void {
  const previous = settingsCache?.data ?? {
    config: null,
    status: null,
    library: null,
    quota: null,
    cloudAccount: null,
  };
  const nextData: SettingsSnapshot = {
    config: patch.config !== undefined ? patch.config : previous.config,
    status: patch.status !== undefined ? patch.status : previous.status,
    library: patch.library !== undefined ? patch.library : previous.library,
    quota: patch.quota !== undefined ? patch.quota : previous.quota,
    cloudAccount: patch.cloudAccount !== undefined ? patch.cloudAccount : previous.cloudAccount,
  };
  settingsCache = {
    data: nextData,
    updatedAt: options?.refreshAll || !settingsCache ? Date.now() : settingsCache.updatedAt,
    libraryEpoch: options?.libraryEpoch ?? settingsCache?.libraryEpoch ?? storageCacheEpoch,
    cloudEpoch: options?.cloudEpoch ?? settingsCache?.cloudEpoch ?? cloudCacheEpoch,
  };
}

/**
 * 本地磁盘占用或游戏库条目发生变化时调用（安装/卸载/删除/更新/打包/清 ZIP/存档变更/改名/换封面/库迁移）。
 *
 * - 标记存储总览缓存过期（下次进入仍秒出旧值 + 后台静默重扫）；
 * - 仅标记设置页的 `library` 分片过期（不浪费网盘请求重拉配额）。
 */
export function invalidateLocalStorageCaches(): void {
  storageCacheEpoch++;
}

export function getCachedCloudSaveOverview(gameUid: string): {
  data: CloudSaveOverview;
  stale: boolean;
} | null {
  const entry = cloudSaveCache.get(gameUid);
  if (!entry) return null;
  const expired = Date.now() - entry.fetchedAt >= CLOUD_SAVE_OVERVIEW_TTL_MS;
  const stale = expired
    || entry.storageEpoch !== storageCacheEpoch
    || entry.cloudEpoch !== cloudCacheEpoch;
  return { data: entry.data, stale };
}

export function rememberCloudSaveOverview(
  gameUid: string,
  data: CloudSaveOverview,
  startedStorageEpoch = storageCacheEpoch,
  startedCloudEpoch = cloudCacheEpoch,
): void {
  if (cloudSaveCache.has(gameUid)) {
    cloudSaveCache.delete(gameUid);
  }
  cloudSaveCache.set(gameUid, {
    data,
    fetchedAt: Date.now(),
    storageEpoch: startedStorageEpoch,
    cloudEpoch: startedCloudEpoch,
  });
  if (cloudSaveCache.size > MAX_CLOUD_SAVE_CACHE) {
    const oldest = cloudSaveCache.keys().next().value;
    if (oldest !== undefined) cloudSaveCache.delete(oldest);
  }
}

export function invalidateCloudSaveOverview(gameUid?: string): void {
  if (gameUid) cloudSaveCache.delete(gameUid);
  else cloudSaveCache.clear();
}

/**
 * 云端文件或百度账号状态变化时调用（上传/删除本体包、云存档上传/删除、云端档案同步、切换账号）。
 *
 * - `accountChanged: true`：彻底清空设置快照与商店封面 URL 缓存，避免旧账号信息残留；
 * - 默认（仅文件变化）：仅标记设置页的云端分片（`quota` + `cloudAccount`）过期。
 */
export function invalidateCloudCaches(options?: { accountChanged?: boolean }): void {
  cloudCacheEpoch++;
  if (options?.accountChanged) {
    clearCloudGameCoverCache();
    settingsCache = null;
    cloudSaveCache.clear();
  }
}

/** 仅用于测试重置模块内状态。 */
export function resetViewCachesForTest(): void {
  storageCacheEpoch = 0;
  cloudCacheEpoch = 0;
  storageCache = null;
  settingsCache = null;
  cloudSaveCache.clear();
}
