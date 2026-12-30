import type {
  AppSettings,
  ConflictComparisonView,
  DaemonStatusView,
  GameListItem,
  GameWorkbenchBundle,
  ManifestInfoView,
  SnapshotDiff,
  SyncRemoteSummary,
} from "../api/types";

type EventCallback = (event: { event: string; payload: unknown }) => void;

export interface MockTauriController {
  handlers: Record<string, (args?: Record<string, unknown>) => unknown | Promise<unknown>>;
  invocations: Array<{ cmd: string; args?: Record<string, unknown> }>;
  listeners: Map<string, Set<EventCallback>>;
  emit: (eventName: string, payload: unknown) => void;
  reset: () => void;
}

export function createMockTauriController(): MockTauriController {
  const ctrl: MockTauriController = {
    handlers: {},
    invocations: [],
    listeners: new Map(),
    emit(eventName, payload) {
      const cbs = ctrl.listeners.get(eventName);
      if (!cbs) return;
      for (const cb of cbs) {
        cb({ event: eventName, payload });
      }
    },
    reset() {
      ctrl.handlers = createDefaultHandlers();
      ctrl.invocations = [];
      ctrl.listeners.clear();
    },
  };
  ctrl.reset();
  return ctrl;
}

export const SAMPLE_GAMES: GameListItem[] = [
  {
    gameId: "hollow_knight",
    displayName: "Hollow Knight",
    installRoot: "D:\\Games\\HollowKnight",
    executableRel: "hollow_knight.exe",
    platformSource: "steam",
    platformAppId: "367520",
    activeBranch: "main",
    headSnapshotId: "snap-hk-002",
    hasActiveRule: true,
    localBodyPresent: true,
    pendingSuggestionCount: 0,
    hasConflictBranch: false,
    updatedAt: 1735000000,
  },
  {
    gameId: "elden_ring",
    displayName: "Elden Ring",
    installRoot: "D:\\Games\\EldenRing",
    executableRel: "eldenring.exe",
    platformSource: "steam",
    platformAppId: "1245620",
    activeBranch: "main",
    headSnapshotId: "snap-er-001",
    hasActiveRule: true,
    localBodyPresent: true,
    pendingSuggestionCount: 0,
    hasConflictBranch: true,
    updatedAt: 1735001000,
  },
  {
    gameId: "indie_mystery",
    displayName: "Indie Mystery",
    installRoot: "D:\\Games\\IndieMystery",
    executableRel: "game.exe",
    platformSource: "local",
    platformAppId: null,
    activeBranch: "main",
    headSnapshotId: null,
    hasActiveRule: false,
    localBodyPresent: true,
    pendingSuggestionCount: 1,
    hasConflictBranch: false,
    updatedAt: 1735002000,
  },
];

export function makeSampleWorkbench(gameId: string): GameWorkbenchBundle {
  if (gameId === "elden_ring") {
    return {
      game: {
        game_id: "elden_ring",
        display_name: "Elden Ring",
        install_root: "D:\\Games\\EldenRing",
        executable_rel: "eldenring.exe",
        platform_source: "steam",
        platform_app_id: "1245620",
        steam_id_override: null,
        active_branch: "main",
        head_snapshot_id: "snap-er-001",
        created_at: 1735000000,
        updated_at: 1735001000,
      },
      localBodyPresent: true,
      activeRule: {
        schema_version: 1,
        game_id: "elden_ring",
        source: "manifest",
        confidence: 95,
        scopes: [
          {
            kind: "file",
            id: "s1",
            root: "<winAppData>/EldenRing/<steamId>",
            policy: "include_globs",
            include: ["*.sl2"],
          },
        ],
      },
      pendingSuggestions: [],
      branches: [
        {
          game_id: "elden_ring",
          branch_name: "main",
          tip_snapshot_id: "snap-er-001",
          is_conflict: false,
          is_active: true,
          updated_at: 1735001000,
        },
        {
          game_id: "elden_ring",
          branch_name: "conflict/main-from-deck",
          tip_snapshot_id: "snap-er-remote",
          is_conflict: true,
          is_active: false,
          updated_at: 1735001500,
        },
      ],
      snapshots: [
        {
          snapshot_id: "snap-er-001",
          game_id: "elden_ring",
          parent_id: null,
          second_parent_id: null,
          branch_name: "main",
          kind: "exit",
          device_id: "dev-desktop",
          note: "击败女武神",
          file_count: 2,
          registry_count: 0,
          logical_bytes: 28_000_000,
          stored_bytes: 4_200_000,
          pinned: true,
          created_at: 1735001000,
        },
      ],
      workspaceDiff: null,
      syncRefs: [],
    };
  }

  if (gameId === "indie_mystery") {
    return {
      game: {
        game_id: "indie_mystery",
        display_name: "Indie Mystery",
        install_root: "D:\\Games\\IndieMystery",
        executable_rel: "game.exe",
        platform_source: "local",
        platform_app_id: null,
        steam_id_override: null,
        active_branch: "main",
        head_snapshot_id: null,
        created_at: 1735000000,
        updated_at: 1735002000,
      },
      activeRule: null,
      pendingSuggestions: [
        {
          suggestion_id: "sugg-indie-1",
          game_id: "indie_mystery",
          session_id: "sess-1",
          proposed_yaml: "schema_version: 1\ngame_id: indie_mystery\nscopes:\n  - kind: file\n",
          summary_json: JSON.stringify({
            overall_confidence: 92,
            filtered_noise_count: 14,
            file_evaluations: [
              {
                template_path: "<winAppData>/IndieMystery/saves/slot1.sav",
                score: 94,
                verdict: "confirmed_save",
                factors: [
                  { code: "atomic_replace", delta: 28, reason: "检测到游戏原子替换落盘" },
                  { code: "save_ext", delta: 25, reason: "典型存档扩展名 .sav" },
                ],
              },
            ],
            registry_evaluations: [],
          }),
          status: "pending",
          created_at: 1735002000,
        },
      ],
      branches: [],
      snapshots: [],
      workspaceDiff: null,
      syncRefs: [],
    };
  }

  return {
    game: {
      game_id: "hollow_knight",
      display_name: "Hollow Knight",
      install_root: "D:\\Games\\HollowKnight",
      executable_rel: "hollow_knight.exe",
      platform_source: "steam",
      platform_app_id: "367520",
      steam_id_override: null,
      active_branch: "main",
      head_snapshot_id: "snap-hk-002",
      created_at: 1735000000,
      updated_at: 1735000500,
    },
    activeRule: {
      schema_version: 1,
      game_id: "hollow_knight",
      source: "engine_plugin",
      confidence: 90,
      scopes: [
        {
          kind: "file",
          id: "unity-saves",
          root: "<winLocalAppDataLow>/Team Cherry/Hollow Knight",
          policy: "include_globs",
          include: ["user*.dat"],
        },
      ],
    },
    pendingSuggestions: [],
    branches: [
      {
        game_id: "hollow_knight",
        branch_name: "main",
        tip_snapshot_id: "snap-hk-002",
        is_conflict: false,
        is_active: true,
        updated_at: 1735000500,
      },
      {
        game_id: "hollow_knight",
        branch_name: "steel-soul",
        tip_snapshot_id: "snap-hk-001",
        is_conflict: false,
        is_active: false,
        updated_at: 1735000100,
      },
    ],
    snapshots: [
      {
        snapshot_id: "snap-hk-002",
        game_id: "hollow_knight",
        parent_id: "snap-hk-auto-2",
        second_parent_id: null,
        branch_name: "main",
        kind: "exit",
        device_id: "dev-desktop",
        note: "白宫通关",
        file_count: 3,
        registry_count: 1,
        logical_bytes: 1_048_576,
        stored_bytes: 120_000,
        pinned: false,
        created_at: 1735000500,
      },
      {
        snapshot_id: "snap-hk-auto-2",
        game_id: "hollow_knight",
        parent_id: "snap-hk-auto-1",
        second_parent_id: null,
        branch_name: "main",
        kind: "autosave",
        device_id: "dev-desktop",
        note: null,
        file_count: 3,
        registry_count: 1,
        logical_bytes: 1_048_576,
        stored_bytes: 18_000,
        pinned: false,
        created_at: 1735000400,
      },
      {
        snapshot_id: "snap-hk-auto-1",
        game_id: "hollow_knight",
        parent_id: "snap-hk-001",
        second_parent_id: null,
        branch_name: "main",
        kind: "autosave",
        device_id: "dev-desktop",
        note: null,
        file_count: 3,
        registry_count: 1,
        logical_bytes: 1_048_576,
        stored_bytes: 16_000,
        pinned: false,
        created_at: 1735000300,
      },
      {
        snapshot_id: "snap-hk-001",
        game_id: "hollow_knight",
        parent_id: null,
        second_parent_id: null,
        branch_name: "main",
        kind: "manual",
        device_id: "dev-desktop",
        note: "初始存档",
        file_count: 2,
        registry_count: 0,
        logical_bytes: 512_000,
        stored_bytes: 95_000,
        pinned: true,
        created_at: 1735000100,
      },
    ],
    workspaceDiff: null,
    syncRefs: [
      {
        remoteId: "remote-1",
        remoteName: "NAS WebDAV",
        remoteDriver: "webdav",
        remoteTipId: "snap-hk-002",
        lastSyncedAt: 1735000550,
        inSyncWithHead: true,
      },
    ],
  };
}

function createDefaultHandlers(): Record<
  string,
  (args?: Record<string, unknown>) => unknown | Promise<unknown>
> {
  const settings: AppSettings = {
    hotSnapshotEnabled: true,
    hotSnapshotCooldownSec: 60,
    autoSyncOnExit: true,
    autoSyncBeforeLaunch: true,
    retentionPolicy: {
      keep_versions_per_branch: 20,
      keep_autosaves_per_game: 2,
    },
    bodyArchiveExtensionEnabled: true,
    managedLibraryRoot: "D:\\GameSaverLibrary",
    customEnginePluginsDir: null,
    deviceId: "dev-desktop",
    deviceName: "Desktop-PC",
  };
  const manifest: ManifestInfoView = {
    entryCount: 256,
    etag: "etag-v2",
    compiledAt: 1735000000,
  };
  const daemon: DaemonStatusView = {
    status: "connected",
    version: "2.0.0-alpha.1",
    rssBytes: 8_388_608,
    ioProvidersActive: true,
    verifiedUserSid: "S-1-5-21-1001",
  };
  const remotes: SyncRemoteSummary[] = [
    {
      remoteId: "remote-1",
      name: "NAS WebDAV",
      driver: "webdav",
      e2eEnabled: true,
      e2eUnlocked: true,
      enabled: true,
    },
  ];
  const diff: SnapshotDiff = {
    added_files: ["user1.dat.bak"],
    modified_files: ["user1.dat"],
    removed_files: [],
    changed_registries: ["HKCU\\Software\\Team Cherry\\Hollow Knight"],
  };
  const conflictComp: ConflictComparisonView = {
    game_id: "elden_ring",
    local_branch: "main",
    conflict_branch: "conflict/main-from-deck",
    common_ancestor_id: "snap-er-base",
    local_tip_id: "snap-er-001",
    remote_tip_id: "snap-er-remote",
    local_device_id: "dev-desktop",
    remote_device_id: "dev-steamdeck",
    local_updated_at: 1735001000,
    remote_updated_at: 1735001500,
    local_diff_from_base: {
      added_files: [],
      modified_files: ["ER0000.sl2"],
      removed_files: [],
      changed_registries: [],
    },
    remote_diff_from_base: {
      added_files: ["ER0000.sl2.bak"],
      modified_files: ["ER0000.sl2"],
      removed_files: [],
      changed_registries: [],
    },
  };

  const handlers: Record<
    string,
    (args?: Record<string, unknown>) => unknown | Promise<unknown>
  > = {
    library_list_games: () => [...SAMPLE_GAMES],
    library_probe_paths: () => [
      {
        suggestedGameId: "probably_stolen",
        displayName: "Probably Stolen",
        installRoot: "E:\\Steam\\steamapps\\common\\Probably Stolen",
        executableRel: "Probably Stolen.exe",
        platformSource: "steam",
        platformAppId: "3123450",
        identityBasis: "steam_app_id",
        identityDetail: "Steam AppID 3123450",
        recognition: {
          tier: "l1_engine_plugin",
          confidence: 90,
          direct_activate: true,
          rule: {
            schema_version: 1,
            game_id: "probably_stolen",
            source: "engine_plugin",
            confidence: 90,
            scopes: [],
          },
          candidates_for_etw: [],
          explanations: ["Unity 引擎直通"],
        },
      },
    ],
    library_scan_directory: () => [
      {
        suggestedGameId: "celeste",
        displayName: "Celeste",
        installRoot: "D:\\SteamLibrary\\steamapps\\common\\Celeste",
        executableRel: "Celeste.exe",
        platformSource: "steam",
        platformAppId: "504230",
        identityBasis: "steam_app_id",
        identityDetail: "Steam AppID 504230",
        recognition: {
          tier: "l0_manifest",
          confidence: 95,
          direct_activate: true,
          rule: {
            schema_version: 1,
            game_id: "celeste",
            source: "manifest",
            confidence: 95,
            scopes: [],
          },
          candidates_for_etw: [],
          explanations: ["命中 Ludusavi 知识库"],
        },
      },
    ],
    library_register_games: (args) => {
      const items = (args?.items as Array<{ gameId: string; displayName: string }>) ?? [];
      return items.map((i) => ({
        game_id: i.gameId,
        display_name: i.displayName,
        install_root: "D:\\Games",
        executable_rel: "game.exe",
        platform_source: "steam",
        platform_app_id: null,
        steam_id_override: null,
        active_branch: "main",
        head_snapshot_id: null,
        created_at: 1735003000,
        updated_at: 1735003000,
      }));
    },
    library_update_install_root: () => undefined,
    library_rename_game: (args) => ({
      game_id: String(args?.gameId ?? "indie_mystery"),
      display_name: String(args?.displayName ?? "Renamed Game"),
      install_root: "D:\\Games\\IndieMystery",
      executable_rel: "game.exe",
      platform_source: "local",
      platform_app_id: null,
      steam_id_override: null,
      active_branch: "main",
      head_snapshot_id: null,
      created_at: 1735000000,
      updated_at: 1735004500,
    }),
    library_migrate_to_managed: (args) => {
      const gameId = String(args?.gameId ?? "indie_mystery");
      return {
        game_id: gameId,
        display_name: "Indie Mystery",
        install_root: `D:\\GameSaverLibrary\\${gameId}`,
        executable_rel: "game.exe",
        platform_source: "managed_body",
        platform_app_id: null,
        steam_id_override: null,
        active_branch: "main",
        head_snapshot_id: null,
        created_at: 1735000000,
        updated_at: 1735004000,
      };
    },
    library_uninstall_managed_body: (args) => {
      const gameId = String(args?.gameId ?? "indie_mystery");
      return {
        gameId,
        removedDir: `D:\\GameSaverLibrary\\${gameId}`,
        reclaimedBytes: 524_288_000,
        safetySnapshotId: "snap-pre-uninstall-1",
      };
    },
    library_open_install_dir: (args) => {
      const gameId = String(args?.gameId ?? "indie_mystery");
      return `D:\\GameSaverLibrary\\${gameId}`;
    },
    library_preview_body_update: (args) => {
      const gameId = String(args?.gameId ?? "indie_mystery");
      const sourcePath = String(args?.sourcePath ?? "E:\\Downloads\\NewVersion");
      const mode = (args?.modeOverride as "full_replace" | "overlay_patch" | null) ?? "full_replace";
      return {
        gameId,
        sourceInput: sourcePath,
        resolvedSourceDir: sourcePath,
        unwrappedNestedDir: false,
        recommendedMode: "full_replace",
        selectedMode: mode,
        targetDir: `D:\\GameSaverLibrary\\${gameId}`,
        localBodyPresent: true,
        currentExecutableRel: "Game.exe",
        detectedExecutableRel: "Game.exe",
        executableChanged: false,
        identityWarning: null,
        patchAlignmentWarning: null,
        sourceFileCount: 120,
        sourceTotalBytes: 256 * 1024 * 1024,
        skippedSaveFiles: 2,
        overwriteFileCount: mode === "overlay_patch" ? 10 : 0,
        addedFileCount: mode === "overlay_patch" ? 3 : 0,
        newPortableSaveScopes: [],
        requiredDiskBytes: 384 * 1024 * 1024,
        diskSpaceOk: true,
        diskSpaceError: null,
        canApply: true,
        blockingReason: null,
      };
    },
    library_apply_body_update: (args) => {
      const gameId = String(args?.gameId ?? "indie_mystery");
      const req = (args?.request ?? {}) as {
        mode?: "full_replace" | "overlay_patch";
        newDisplayName?: string | null;
      };
      return {
        gameId,
        mode: req.mode ?? "full_replace",
        targetDir: `D:\\GameSaverLibrary\\${gameId}`,
        executableRel: "Game.exe",
        displayName: req.newDisplayName?.trim() || "Indie Mystery",
        copiedFiles: 120,
        overwrittenFiles: req.mode === "overlay_patch" ? 10 : 0,
        addedFiles: req.mode === "overlay_patch" ? 3 : 120,
        skippedSaveFiles: 2,
        totalBytesWritten: 256 * 1024 * 1024,
        safetySnapshotId: "snap-pre-update-1",
        savesRestored: (req.mode ?? "full_replace") === "full_replace",
        mergedPortableScopes: [],
      };
    },
    library_get_cover: (args) =>
      args?.gameId === "hollow_knight"
        ? { dataUrl: "data:image/png;base64,iVBORw0KGgo=", source: "steam_cache" }
        : null,
    library_set_cover_file: () => ({
      dataUrl: "data:image/png;base64,iVBORw0KGgoCustom==",
      source: "custom",
    }),
    library_set_cover_url: () => ({
      dataUrl: "data:image/jpeg;base64,/9j/4AAQSkZJRg==",
      source: "custom",
    }),
    library_set_cover_clipboard: () => ({
      dataUrl: "data:image/png;base64,iVBORw0KGgoClipboard==",
      source: "custom",
    }),
    library_set_cover_data_url: (args) => ({
      dataUrl: String(args?.dataUrl ?? "data:image/png;base64,iVBORw0KGgoCropped=="),
      source: "custom",
    }),
    library_capture_screen_frame: () => ({
      dataUrl:
        "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO7+8l8AAAAASUVORK5CYII=",
      width: 1920,
      height: 1080,
    }),
    library_arm_cover_capture: () => ({
      captureId: "cap-hotkey-1",
      shortcut: "Ctrl + Alt + S",
    }),
    library_discard_cover_capture: () => undefined,
    library_clear_cover: () => null,
    vault_get_workbench: (args) => makeSampleWorkbench(String(args?.gameId ?? "hollow_knight")),
    vault_get_snapshot_detail: (args) => ({
      snapshotId: String(args?.snapshotId ?? "snap-hk-002"),
      gameId: "hollow_knight",
      branchName: "main",
      kind: "exit",
      deviceId: "dev-local",
      createdAt: 1735001000,
      parentId: "snap-hk-001",
      totalLogicalBytes: 876_584,
      files: [
        {
          scopeId: "portable-root-saves-1",
          scopeRootTemplate: "<gameRoot>",
          resolvedRoot: "E:\\GAMEsaver2games\\lovelymoment-414d2c10",
          relPath: "tyranoproject_tyrano_data.sav",
          size: 502_633,
          mtimeUnix: 1735000990,
          contentHash: "a1b2c3d4e5f60708",
        },
        {
          scopeId: "portable-root-saves-1",
          scopeRootTemplate: "<gameRoot>",
          resolvedRoot: "E:\\GAMEsaver2games\\lovelymoment-414d2c10",
          relPath: "tyranoproject_tyrano_quick_save.sav",
          size: 372_822,
          mtimeUnix: 1735000980,
          contentHash: "1122334455667788",
        },
        {
          scopeId: "portable-root-saves-1",
          scopeRootTemplate: "<gameRoot>",
          resolvedRoot: "E:\\GAMEsaver2games\\lovelymoment-414d2c10",
          relPath: "tyranoproject_sf.sav",
          size: 1_129,
          mtimeUnix: 1735000970,
          contentHash: "9988776655443322",
        },
      ],
      registries: [
        {
          scopeId: "unity-player-prefs",
          rootTemplate: "<hkcu>\\Software\\TeamCherry\\HollowKnight",
          keyCount: 1,
          valueCount: 8,
          treeHash: "cafebabe01020304",
        },
      ],
    }),
    vault_diff_snapshots: () => diff,
    vault_restore_snapshot: (args) => ({
      game_id: String(args?.gameId ?? ""),
      pre_restore_snapshot_id: "snap-pre-restore-999",
      restored_snapshot_id: String(args?.snapshotId ?? ""),
      active_branch: "main",
      files_written: 3,
      files_removed: 0,
      registries_restored: 1,
    }),
    vault_apply_rule: () => "rule-v2",
    vault_save_manual_rule: (args) => ({
      schema_version: 2,
      game_id: String(args?.gameId ?? ""),
      source: "user_manual",
      confidence: 100,
      scopes: (args?.scopes as unknown[]) ?? [],
      notes: ["用户手动配置存档规则"],
    }),
    session_list_active: () => [],
    session_force_stop: () => true,
    session_launch_game: () => ({
      kind: "started",
      sessionId: "sess-mock-1",
      pid: 4321,
      preLaunchSnapshot: null,
    }),
    daemon_get_status: () => daemon,
    sync_list_remotes: () => remotes,
    sync_inspect_game: (args) => ({
      game_id: String(args?.gameId ?? ""),
      branch_name: String(args?.branch ?? "main"),
      local_tip: "snap-hk-002",
      relation: "UpToDate",
    }),
    sync_run_game: (args) => ({
      game_id: String(args?.gameId ?? ""),
      branch_name: String(args?.branch ?? "main"),
      outcome: {
        Pushed: {
          tip_snapshot_id: "snap-hk-002",
          uploaded_packs: 1,
          uploaded_objects: 29,
          uploaded_manifests: 1,
        },
      },
    }),
    sync_publish_catalog: (args) => ({
      remoteId: String(args?.remoteId ?? "remote-1"),
      publishedGames: 3,
    }),
    sync_list_remote_catalog: () => [
      {
        gameId: "dlsite-rj01234567",
        displayName: "救生员狂热",
        executableRel: "Game.exe",
        platformSource: "local",
        platformAppId: null,
        activeBranch: "main",
        hasRule: true,
        ruleSource: "etw_learned",
        fromDeviceName: "Desktop-Main",
        updatedAt: 1735002000,
        localMatchedGameId: null,
        localHasRule: false,
      },
      {
        gameId: "indie_mystery",
        displayName: "Indie Mystery",
        executableRel: "game.exe",
        platformSource: "local",
        platformAppId: null,
        activeBranch: "main",
        hasRule: true,
        ruleSource: "user_manual",
        fromDeviceName: "Desktop-Main",
        updatedAt: 1735001500,
        localMatchedGameId: "indie_mystery",
        localHasRule: false,
      },
    ],
    sync_bind_remote_game: (args) => ({
      gameId: String(args?.remoteGameId ?? ""),
      registeredNew: !args?.remoteGameId || args?.remoteGameId === "dlsite-rj01234567",
      ruleApplied: true,
      savesRestored: true,
      syncOutcome: null,
    }),
    sync_hydrate_cloud_library: (args) => {
      const remoteId = String(args?.remoteId ?? "remote-1");
      const cards = (handlers.body_ext_list_store?.({ remoteId }) ?? []) as Array<{
        versions?: Array<{ archive_bytes: number }>;
      }>;
      const totalBytes = cards.reduce(
        (sum, c) => sum + (c.versions ?? []).reduce((s, v) => s + v.archive_bytes, 0),
        0,
      );
      return {
        remoteId,
        totalCloudGames: cards.length,
        newlyRegistered: 0,
        steamAutoMatched: 0,
        rulesImported: 0,
        coversQueued: 0,
        bodyGamesCount: cards.length,
        totalCloudBodyBytes: totalBytes,
        storeCards: cards,
      };
    },
    sync_save_remote: (args) => {
      const input = args?.input as { name: string; driver: string; e2eEnabled: boolean; enabled: boolean };
      return {
        remoteId: "remote-baidu-1",
        name: input?.name ?? "百度网盘",
        driver: input?.driver ?? "baidu",
        e2eEnabled: input?.e2eEnabled ?? false,
        e2eUnlocked: !(input?.e2eEnabled ?? false),
        enabled: input?.enabled ?? true,
      };
    },
    sync_delete_remote: () => undefined,
    sync_test_remote: () => ({
      reachable: true,
      repoInitialized: true,
      repoE2eEnabled: true,
      modeMismatch: true,
      entryCount: 1,
      message: "连接正常，但云端目录已有加密仓库标记 (repo.json)",
    }),
    sync_reset_remote_repo: () => undefined,
    sync_baidu_oauth_authorize: () => ({
      accessToken: "bd-access-token-ok",
      refreshToken: "bd-refresh-token-ok",
      expiresIn: 2592000,
      expiresAtUnix: 1737592000,
    }),
    sync_get_conflict_comparison: () => conflictComp,
    sync_resolve_conflict: () => ({
      choice: "KeepLocalAndSupersede",
      merged_snapshot_id: "snap-merged-1",
      restore_report: null,
    }),
    settings_get: () => [{ ...settings }, manifest],
    settings_update: (args) => {
      Object.assign(settings, args?.settings ?? {});
      return { ...settings };
    },
    body_ext_package_game: (args) => ({
      format_version: 1,
      game_id: String(args?.gameId ?? "indie_mystery"),
      version_id: "v-1735005000",
      version_label: (args?.versionLabel as string | null | undefined) ?? null,
      display_name: "Indie Mystery",
      executable_rel: "game.exe",
      file_count: 128,
      total_raw_bytes: 512_000_000,
      archive_bytes: 210_000_000,
      archive_blake3: "deadbeef01234567",
      excluded_patterns: ["<gameRoot>/saves"],
      created_at: 1735005000,
    }),
    body_ext_list_remote: (args) => [
      {
        format_version: 1,
        game_id: String(args?.gameId ?? "indie_mystery"),
        version_id: "v-1735005000",
        display_name: "Indie Mystery",
        executable_rel: "game.exe",
        file_count: 128,
        total_raw_bytes: 512_000_000,
        archive_bytes: 210_000_000,
        archive_blake3: "deadbeef01234567",
        excluded_patterns: ["<gameRoot>/saves"],
        created_at: 1735005000,
      },
    ],
    body_ext_get_cached_store: () => [],
    body_ext_list_store: () => [
      {
        gameId: "indie_mystery",
        displayName: "Indie Mystery",
        executableRel: "game.exe",
        latestVersionId: "v-1735005000",
        latestArchiveBytes: 210_000_000,
        latestTotalRawBytes: 512_000_000,
        latestFileCount: 128,
        latestCreatedAt: 1735005000,
        versionCount: 2,
        versions: [
          {
            format_version: 1,
            game_id: "indie_mystery",
            version_id: "v-1735005000",
            display_name: "Indie Mystery",
            executable_rel: "game.exe",
            file_count: 128,
            total_raw_bytes: 512_000_000,
            archive_bytes: 210_000_000,
            archive_blake3: "deadbeef01234567",
            excluded_patterns: ["<gameRoot>/saves"],
            created_at: 1735005000,
          },
          {
            format_version: 1,
            game_id: "indie_mystery",
            version_id: "v-1735001000",
            display_name: "Indie Mystery",
            executable_rel: "game.exe",
            file_count: 120,
            total_raw_bytes: 480_000_000,
            archive_bytes: 198_000_000,
            archive_blake3: "cafebabe01234567",
            excluded_patterns: ["<gameRoot>/saves"],
            created_at: 1735001000,
          },
        ],
        inLocalLibrary: true,
        localBodyPresent: true,
        localInstallRoot: "D:\\Games\\IndieMystery",
        cover: null,
      },
      {
        gameId: "dlsite-rj01234567",
        displayName: "救生员狂热",
        executableRel: "Game.exe",
        latestVersionId: "v-1735006000",
        latestArchiveBytes: 420_000_000,
        latestTotalRawBytes: 860_000_000,
        latestFileCount: 342,
        latestCreatedAt: 1735006000,
        versionCount: 1,
        versions: [
          {
            format_version: 1,
            game_id: "dlsite-rj01234567",
            version_id: "v-1735006000",
            display_name: "救生员狂热",
            executable_rel: "Game.exe",
            file_count: 342,
            total_raw_bytes: 860_000_000,
            archive_bytes: 420_000_000,
            archive_blake3: "aabbccdd01234567",
            excluded_patterns: ["<gameRoot>/www/save"],
            created_at: 1735006000,
          },
        ],
        inLocalLibrary: false,
        localBodyPresent: false,
        localInstallRoot: null,
        cover: {
          dataUrl: "data:image/png;base64,iVBORw0KGgoStoreCover==",
          source: "custom",
        },
      },
    ],
    body_ext_delete_version: () => undefined,
    body_ext_install: (args) => {
      const gameId = String(args?.gameId ?? "dlsite-rj01234567");
      const versionId = String(args?.versionId ?? "v-1735006000");
      const targetDir = args?.targetDir
        ? String(args.targetDir)
        : `D:\\GameSaverLibrary\\${gameId}`;
      return {
        install: {
          game_id: gameId,
          version_id: versionId,
          install_dir: targetDir,
          extracted_files: 342,
          executable_rel: "Game.exe",
        },
        registeredInLibrary: gameId === "dlsite-rj01234567",
        ruleImported: true,
        savesRestored: true,
        safetySnapshotId: null,
      };
    },
    body_ext_list_transfers: () => [],
    body_ext_cancel_transfer: (args) => ({
      transferId: String(args?.transferId ?? "tx-1"),
      gameId: "hollow_knight",
      gameName: "Hollow Knight",
      remoteId: "remote-1",
      kind: "body_upload",
      direction: "push",
      status: "cancelled",
      phase: "uploading",
      stage: "任务已取消（已保留本地暂存归档，可直接续传或清理）",
      percent: 65,
      doneBytes: 26 * 1024 * 1024,
      totalBytes: 40 * 1024 * 1024,
      speedBytesPerSec: 0,
      doneFiles: 120,
      totalFiles: 120,
      versionId: "v-1",
      archiveReady: true,
      stagingBytes: 40 * 1024 * 1024,
      uploadedParts: 6,
      totalParts: 10,
      errorMessage: null,
      canCancel: false,
      canRetry: true,
      canDiscard: true,
      createdAt: 1735005000,
      updatedAt: 1735005100,
    }),
    body_ext_retry_transfer: (args) => ({
      transferId: String(args?.transferId ?? "tx-1"),
      gameId: "hollow_knight",
      gameName: "Hollow Knight",
      remoteId: "remote-1",
      kind: "body_upload",
      direction: "push",
      status: "done",
      phase: "done",
      stage: "纯净本体上传完成（120 个文件）",
      percent: 100,
      doneBytes: 40 * 1024 * 1024,
      totalBytes: 40 * 1024 * 1024,
      speedBytesPerSec: 0,
      doneFiles: 120,
      totalFiles: 120,
      versionId: "v-1",
      archiveReady: false,
      stagingBytes: 0,
      uploadedParts: 10,
      totalParts: 10,
      errorMessage: null,
      canCancel: false,
      canRetry: false,
      canDiscard: true,
      createdAt: 1735005000,
      updatedAt: 1735005200,
    }),
    body_ext_discard_transfer: (args) => ({
      transferId: String(args?.transferId ?? "tx-1"),
      reclaimedBytes: 40 * 1024 * 1024,
    }),
  };
  return handlers;
}
