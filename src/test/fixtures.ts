import { nextTick } from "vue";
import type {
  AppTask,
  BaiduConfigView,
  BaiduStatus,
  CloudGamePage,
  CloudGameSummary,
  ElevationStatus,
  RemoteBodyPackageList,
} from "../api";
import {
  DEFAULT_EXCLUDE_DIRECTORIES,
  DEFAULT_EXCLUDE_PATTERNS,
  createDefaultSaveScope,
  type CloudSaveManifestVersion,
  type CloudSaveOverview,
  type Game,
  type GameDetailView,
  type GameRuntime,
  type SaveProfile,
  type SaveVersionSummary,
} from "../domain/game";
import { tauriMock, type InvokeHandler } from "./tauriMock";

export async function flushUi(rounds = 4): Promise<void> {
  for (let i = 0; i < rounds; i += 1) {
    await Promise.resolve();
    await nextTick();
  }
}

export function makeGame(overrides: Partial<Game> = {}): Game {
  const gameUid = overrides.gameUid ?? "uid-elden";
  const gameKey = overrides.gameKey ?? "elden-ring";
  return {
    gameUid,
    gameKey,
    displayName: "Elden Ring",
    managedPath: `E:\\GameSaver\\games\\${gameUid}`,
    lifecycle: "active",
    health: "ready",
    cloudStatus: "synced",
    launch: {
      executableRelativePath: "game.exe",
      arguments: [],
    },
    saveProfileId: `profile-${gameUid}`,
    saveProtectionSkipped: false,
    latestSaveVersionId: "ver-1",
    lastPlayedAt: "1700000100",
    addedAt: "1700000000",
    ...overrides,
  };
}

export function makeSaveProfile(gameUid: string, overrides: Partial<SaveProfile> = {}): SaveProfile {
  return {
    profileId: `profile-${gameUid}`,
    gameUid,
    executableHash: "exe-hash",
    scopes: [
      {
        ...createDefaultSaveScope(`E:\\GameSaver\\games\\${gameUid}\\saves`, "managed_game"),
        confirmedFiles: ["slot1.sav"],
      },
    ],
    detectionEvidence: ["manual"],
    confidence: 100,
    enabled: true,
    keepVersions: 5,
    createdAt: "1700000000",
    updatedAt: "1700000000",
    ...overrides,
  };
}

export function makeSaveVersionSummary(
  overrides: Partial<SaveVersionSummary> = {},
): SaveVersionSummary {
  return {
    versionId: "ver-1",
    createdAt: "1700000100",
    totalBytes: 4096,
    fileCount: 2,
    isCurrent: true,
    ...overrides,
  };
}

export function makeTask(overrides: Partial<AppTask> = {}): AppTask {
  return {
    taskId: "task-1",
    taskType: "sync_cloud_save",
    category: "cloud_save_sync",
    cancellable: true,
    status: "running",
    progress: 40,
    message: "正在上传存档包",
    gameUid: "uid-elden",
    createdAt: "1700000200000",
    ...overrides,
  };
}

export function makeCloudVersion(
  overrides: Partial<CloudSaveManifestVersion> = {},
): CloudSaveManifestVersion {
  const versionId = overrides.versionId ?? "ver-cloud-1";
  return {
    versionId,
    createdAt: "1700000500",
    packagePath: `/apps/GameSaver/saves/elden-ring/${versionId}.zip`,
    packageFsId: 1001,
    packageSize: 2048,
    packageSha256: "a".repeat(64),
    fileCount: 2,
    totalBytes: 4096,
    deviceName: "DESKTOP-TEST",
    ...overrides,
  };
}

export function makeCloudOverview(overrides: Partial<CloudSaveOverview> = {}): CloudSaveOverview {
  return {
    status: {
      autoSyncSave: true,
      localVersionCount: 1,
      cloudVersionCount: 1,
      latestLocalCreatedAt: "1700000100",
      latestCloudCreatedAt: "1700000100",
      latestCloudVersionId: "ver-1",
      syncState: "synced",
      warnings: [],
      localUncommittedChanges: false,
      ...overrides.status,
    },
    versions: overrides.versions ?? [makeCloudVersion({ versionId: "ver-1", createdAt: "1700000100" })],
  };
}

export function makeGameDetailView(
  game: Game,
  overrides: Partial<GameDetailView> = {},
): GameDetailView {
  const profile = overrides.saveProfile !== undefined ? overrides.saveProfile : makeSaveProfile(game.gameUid);
  return {
    precheck: {
      gameUid: game.gameUid,
      canLaunch: true,
      bodyDirectoryExists: true,
      executableExists: true,
      saveProfileReady: profile !== null,
      validScopeCount: profile?.scopes.length ?? 0,
      issues: [],
    },
    versions: [makeSaveVersionSummary({ versionId: game.latestSaveVersionId ?? "ver-1" })],
    runtime: null,
    bodyVersions: [],
    saveProfile: profile,
    ...overrides,
  };
}

export function makeCloudGameSummary(
  overrides: Partial<CloudGameSummary> = {},
): CloudGameSummary {
  const gameKey = overrides.gameKey ?? "sekiro";
  const versionId = overrides.versionId ?? "body-v1";
  const packagePath = overrides.packagePath ?? `/apps/GameSaver/games/${gameKey}/body/${versionId}.zip`;
  return {
    gameKey,
    gameUid: overrides.gameUid ?? `uid-${gameKey}`,
    displayName: "Sekiro",
    executableRelativePath: "sekiro.exe",
    arguments: [],
    versionId,
    packagePath,
    packageFsId: 2001,
    packageSize: 1024 * 1024 * 256,
    packageSha256: "b".repeat(64),
    fileCount: 42,
    totalBytes: 1024 * 1024 * 512,
    createdAt: "1700000000",
    installed: false,
    hasCover: false,
    versions: [
      {
        versionId,
        path: packagePath,
        fsId: 2001,
        size: 1024 * 1024 * 256,
        packageSha256: "b".repeat(64),
        fileCount: 42,
        totalBytes: 1024 * 1024 * 512,
        createdAt: "1700000000",
        syncState: "synced",
        manifestVerified: true,
      },
    ],
    ...overrides,
  };
}

export function makeBaiduConfig(overrides: Partial<BaiduConfigView> = {}): BaiduConfigView {
  return {
    configured: true,
    appKey: "mock-app-key",
    secretKeyConfigured: true,
    autoUploadBody: false,
    autoSyncSave: true,
    checkCloudSaveOnLaunch: true,
    cloudSaveKeepLimit: 10,
    ...overrides,
  };
}

export function makeBaiduStatus(overrides: Partial<BaiduStatus> = {}): BaiduStatus {
  return {
    authorized: true,
    expired: false,
    reauthorizationRequired: false,
    ...overrides,
  };
}

export interface AppBackendMockState {
  games: Game[];
  tasks: AppTask[];
  taskDetails: Record<string, AppTask>;
  runtimes: Record<string, GameRuntime | null>;
  details: Record<string, GameDetailView>;
  cloudOverviews: Record<string, CloudSaveOverview>;
  remotePackages: Record<string, RemoteBodyPackageList>;
  baiduConfig: BaiduConfigView;
  baiduStatus: BaiduStatus;
  elevation: ElevationStatus;
  cachedCloudGames: CloudGamePage | null;
  cloudGamesPage: CloudGamePage;
}

export function setupAppBackendMock(
  initial: Partial<AppBackendMockState> = {},
  overrides: Record<string, InvokeHandler> = {},
): AppBackendMockState {
  const defaultGames = initial.games ?? [makeGame()];
  const defaultDetails: Record<string, GameDetailView> = {};
  const defaultOverviews: Record<string, CloudSaveOverview> = {};
  for (const game of defaultGames) {
    defaultDetails[game.gameUid] = makeGameDetailView(game);
    defaultOverviews[game.gameUid] = makeCloudOverview();
  }

  const state: AppBackendMockState = {
    games: defaultGames,
    tasks: initial.tasks ?? [],
    taskDetails: initial.taskDetails ?? {},
    runtimes: initial.runtimes ?? {},
    details: { ...defaultDetails, ...(initial.details ?? {}) },
    cloudOverviews: { ...defaultOverviews, ...(initial.cloudOverviews ?? {}) },
    remotePackages: initial.remotePackages ?? {},
    baiduConfig: initial.baiduConfig ?? makeBaiduConfig(),
    baiduStatus: initial.baiduStatus ?? makeBaiduStatus(),
    elevation: initial.elevation ?? { isAdmin: false, canRestartAsAdmin: true },
    cachedCloudGames: initial.cachedCloudGames ?? null,
    cloudGamesPage: initial.cloudGamesPage ?? {
      games: [],
      page: 1,
      pageSize: 12,
      totalCount: 0,
      totalPages: 1,
      hasMore: false,
    },
  };

  tauriMock.mockCommands({
    list_games: () => state.games.map((game) => ({ ...game })),
    get_game: (args) => {
      const uid = String(args?.gameUid ?? "");
      return state.games.find((game) => game.gameUid === uid) ?? null;
    },
    get_game_cover_paths: () => ({}),
    get_game_cover_path: () => null,
    list_tasks: () => state.tasks.map(({ result: _ignored, ...summary }) => summary),
    get_task: (args) => {
      const id = String(args?.taskId ?? "");
      const found = state.taskDetails[id] ?? state.tasks.find((task) => task.taskId === id);
      if (!found) {
        throw new Error(`task not found: ${id}`);
      }
      return { ...found };
    },
    get_elevation_status: () => ({ ...state.elevation }),
    get_baidu_config: () => ({ ...state.baiduConfig }),
    get_baidu_status: () => ({ ...state.baiduStatus }),
    get_game_runtime: (args) => {
      const uid = String(args?.gameUid ?? "");
      return state.runtimes[uid] ?? null;
    },
    get_game_detail_view: (args) => {
      const uid = String(args?.gameUid ?? "");
      if (state.details[uid]) {
        return {
          ...state.details[uid],
          runtime: state.runtimes[uid] ?? state.details[uid].runtime,
        };
      }
      const game = state.games.find((item) => item.gameUid === uid) ?? makeGame({ gameUid: uid });
      return makeGameDetailView(game, { runtime: state.runtimes[uid] ?? null });
    },
    get_cloud_save_overview: (args) => {
      const uid = String(args?.gameUid ?? "");
      return state.cloudOverviews[uid] ?? makeCloudOverview();
    },
    list_remote_body_packages: (args) => {
      const uid = String(args?.gameUid ?? "");
      return (
        state.remotePackages[uid] ?? {
          packages: [],
          manifestAvailable: false,
          manifestStatus: "missing",
          warnings: [],
        }
      );
    },
    get_cached_cloud_games: () => state.cachedCloudGames,
    list_cloud_games: () => state.cloudGamesPage,
    get_default_save_exclusions: () => ({
      excludePatterns: [...DEFAULT_EXCLUDE_PATTERNS],
      excludeDirectories: [...DEFAULT_EXCLUDE_DIRECTORIES],
    }),
    get_pending_game_setup: () => ({
      game: null,
      session: null,
      validationOnly: false,
      taskId: null,
      taskType: null,
    }),
    ...overrides,
  });

  return state;
}
