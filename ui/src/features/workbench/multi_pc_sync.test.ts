import { flushPromises, mount } from "@vue/test-utils";
import { createPinia, setActivePinia } from "pinia";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { createMockTauriController, makeSampleWorkbench } from "../../test/tauriMock";

const mockCtrl = createMockTauriController();

vi.mock("@tauri-apps/api/core", () => ({
  invoke: (cmd: string, args?: Record<string, unknown>) => {
    mockCtrl.invocations.push({ cmd, args });
    const fn = mockCtrl.handlers[cmd];
    if (!fn) return Promise.reject(new Error(`Unhandled mock command: ${cmd}`));
    return Promise.resolve(fn(args));
  },
}));

vi.mock("@tauri-apps/plugin-dialog", () => ({
  open: vi.fn().mockResolvedValue(null),
}));

vi.mock("@tauri-apps/api/event", () => ({
  listen: (eventName: string, cb: (ev: { event: string; payload: unknown }) => void) => {
    let set = mockCtrl.listeners.get(eventName);
    if (!set) {
      set = new Set();
      mockCtrl.listeners.set(eventName, set);
    }
    set.add(cb);
    return Promise.resolve(() => {
      set?.delete(cb);
    });
  },
}));

import App from "../../App.vue";
import { useLibraryStore } from "../../stores/library";

describe("Multi-PC Seamless Sync: Silent Inspect, Pre-Launch Sync & Cloud Body Update Banner", () => {
  beforeEach(() => {
    mockCtrl.reset();
    localStorage.clear();
    document.body.innerHTML = "";
    setActivePinia(createPinia());
  });

  afterEach(() => {
    document.body.innerHTML = "";
  });

  it("silently inspects remote Behind progress on workbench enter, surfaces cloud body update banner, and persists autoSyncBeforeLaunch toggle", async () => {
    const sampleCards = [
      {
        gameId: "muriyarimakura2-970b2394",
        displayName: "MuriYariMakura2",
        executableRel: "MuriYariMakura2.exe",
        latestVersionId: "v-cloud-200",
        latestArchiveBytes: 310_000_000,
        latestTotalRawBytes: 620_000_000,
        latestFileCount: 259,
        latestCreatedAt: 1735009999,
        versionCount: 2,
        versions: [
          {
            format_version: 1,
            game_id: "muriyarimakura2-970b2394",
            version_id: "v-cloud-200",
            version_label: "v1.2 含汉化",
            display_name: "MuriYariMakura2",
            executable_rel: "MuriYariMakura2.exe",
            file_count: 259,
            total_raw_bytes: 620_000_000,
            archive_bytes: 310_000_000,
            archive_blake3: "beef200",
            excluded_patterns: [],
            created_at: 1735009999,
          },
          {
            format_version: 1,
            game_id: "muriyarimakura2-970b2394",
            version_id: "v-cloud-100",
            version_label: "v1.0",
            display_name: "MuriYariMakura2",
            executable_rel: "MuriYariMakura2.exe",
            file_count: 250,
            total_raw_bytes: 600_000_000,
            archive_bytes: 300_000_000,
            archive_blake3: "beef100",
            excluded_patterns: [],
            created_at: 1735001000,
          },
        ],
        inLocalLibrary: true,
        localBodyPresent: true,
        localInstallRoot: "E:\\GAMEsaver2games\\muriyarimakura2-970b2394",
        cover: null,
      },
    ];

    mockCtrl.handlers.library_list_games = () => [
      {
        gameId: "muriyarimakura2-970b2394",
        displayName: "MuriYariMakura2",
        installRoot: "E:\\GAMEsaver2games\\muriyarimakura2-970b2394",
        executableRel: "MuriYariMakura2.exe",
        platformSource: "managed_body",
        platformAppId: null,
        activeBranch: "main",
        headSnapshotId: "snap-local-1",
        hasActiveRule: true,
        localBodyPresent: true,
        pendingSuggestionCount: 0,
        hasConflictBranch: false,
        updatedAt: 1735001000,
      },
    ];
    mockCtrl.handlers.vault_get_workbench = () => {
      const wb = structuredClone(makeSampleWorkbench("hollow_knight"));
      wb.game.game_id = "muriyarimakura2-970b2394";
      wb.game.display_name = "MuriYariMakura2";
      wb.game.platform_source = "managed_body";
      wb.game.install_root = "E:\\GAMEsaver2games\\muriyarimakura2-970b2394";
      wb.game.executable_rel = "MuriYariMakura2.exe";
      wb.game.head_snapshot_id = "snap-local-1";
      if (wb.branches[0]) {
        wb.branches[0].tip_snapshot_id = "snap-local-1";
      }
      wb.localBodyPresent = true;
      wb.installedBodyMeta = {
        versionId: "v-cloud-100",
        versionLabel: "v1.0",
        syncedAt: 1735001000,
      };
      wb.workspaceDiff = null;
      return wb;
    };
    mockCtrl.handlers.body_ext_get_cached_store = () => sampleCards;
    mockCtrl.handlers.body_ext_list_store = () => sampleCards;
    mockCtrl.handlers.sync_hydrate_cloud_library = () => ({
      remoteId: "remote-1",
      totalCloudGames: 1,
      newlyRegistered: 0,
      steamAutoMatched: 0,
      rulesImported: 0,
      coversQueued: 0,
      bodyGamesCount: 1,
      totalCloudBodyBytes: 310_000_000,
      storeCards: sampleCards,
    });
    mockCtrl.handlers.sync_inspect_game = () => ({
      game_id: "muriyarimakura2-970b2394",
      branch_name: "main",
      local_tip: "snap-local-1",
      relation: {
        Behind: {
          target_tip: "snap-remote-9",
          from_device: "DESKTOP-HOME",
        },
      },
    });
    mockCtrl.handlers.session_launch_game = () => ({
      kind: "started",
      sessionId: "sess-pre-sync-1",
      pid: 7777,
      preLaunchSnapshot: null,
      preLaunchSync: {
        status: "pulled",
        remoteName: "baidu",
        fromDevice: "DESKTOP-HOME",
        message: null,
      },
    });

    const pinia = createPinia();
    const wrapper = mount(App, {
      attachTo: document.body,
      global: { plugins: [pinia] },
    });
    await flushPromises();

    useLibraryStore(pinia).selectGame("muriyarimakura2-970b2394");
    await flushPromises();

    // 1. 进工作台自动静默查云端 -> 徽章与按钮立刻反映 DESKTOP-HOME 新进度
    expect(wrapper.find('[data-testid="sync-status-badge"]').text()).toContain(
      "云端有新进度（来自 DESKTOP-HOME）",
    );
    expect(wrapper.find('[data-testid="sync-branch-btn"]').text()).toContain("拉取云端最新进度");

    // 2. 检测到云端已有更新版本体 v1.2 含汉化 -> 顶部提示条展示并支持一键覆盖升级
    const upgradeBanner = wrapper.find('[data-testid="banner-cloud-body-update"]');
    expect(upgradeBanner.exists()).toBe(true);
    expect(upgradeBanner.text()).toContain("v1.2 含汉化");
    await wrapper.find('[data-testid="banner-upgrade-body-btn"]').trigger("click");
    await flushPromises();
    expect(
      mockCtrl.invocations.some(
        (i) => i.cmd === "body_ext_install" && i.args?.versionId === "v-cloud-200",
      ),
    ).toBe(true);

    // 3. 点击启动游戏 -> 展示启动前自动拉取成功提示
    await wrapper.find('[data-testid="launch-game-btn"]').trigger("click");
    await flushPromises();
    expect(wrapper.text()).toContain("启动前已自动同步云端最新存档（来自 DESKTOP-HOME）");

    // 4. 在设置页关闭「启动前自动云同步」并验证持久化调用
    await wrapper.find('[data-testid="nav-settings"]').trigger("click");
    await flushPromises();
    await wrapper.find('[data-testid="switch-auto-sync-before-launch"]').trigger("click");
    await flushPromises();
    const settingsCall = mockCtrl.invocations
      .filter((i) => i.cmd === "settings_update")
      .pop();
    expect((settingsCall?.args?.settings as { autoSyncBeforeLaunch?: boolean })?.autoSyncBeforeLaunch).toBe(
      false,
    );

    wrapper.unmount();
  });

  it("shows device origin badges, active head highlight, readable legacy notes, and one-click return to branch tip when rolled back", async () => {
    mockCtrl.handlers.vault_get_workbench = () => {
      const wb = structuredClone(makeSampleWorkbench("hollow_knight"));
      wb.game.head_snapshot_id = "ed91fb64aaaaaaaa";
      wb.branches = [
        {
          game_id: "hollow_knight",
          branch_name: "main",
          tip_snapshot_id: "8fe26ebebbbbbbbb",
          is_conflict: false,
          is_active: true,
          updated_at: 1798634301,
        },
      ];
      wb.snapshots = [
        {
          snapshot_id: "ed91fb64aaaaaaaa",
          game_id: "hollow_knight",
          parent_id: "23dee802cccccccc",
          second_parent_id: null,
          branch_name: "main",
          kind: "pre_restore",
          device_id: "dev-desktop",
          note: "pre_restore before 8fe26ebe986e703c823877c106b3645e869fc76ad6314e143ac8c0e713f883dc",
          file_count: 6,
          registry_count: 0,
          logical_bytes: 594903,
          stored_bytes: 0,
          pinned: false,
          created_at: 1798634301,
        },
        {
          snapshot_id: "8fe26ebebbbbbbbb",
          game_id: "hollow_knight",
          parent_id: "23dee802cccccccc",
          second_parent_id: null,
          branch_name: "main",
          kind: "exit",
          device_id: "dev-pc-b-9999",
          note: "cloud_import",
          file_count: 7,
          registry_count: 0,
          logical_bytes: 788638,
          stored_bytes: 0,
          pinned: false,
          created_at: 1798634282,
        },
      ];
      wb.syncRefs = [
        {
          remoteId: "remote-1",
          remoteName: "baidu",
          remoteDriver: "baidu",
          remoteTipId: "8fe26ebebbbbbbbb",
          lastSyncedAt: 1798634310,
          inSyncWithHead: true,
        },
      ];
      wb.deviceNames = {
        "dev-desktop": "Desktop-PC",
        "dev-pc-b-9999": "DESKTOP-B",
      };
      return wb;
    };
    mockCtrl.handlers.sync_inspect_game = () => ({
      game_id: "hollow_knight",
      branch_name: "main",
      local_tip: "8fe26ebebbbbbbbb",
      relation: "UpToDate",
      device_names: {
        "dev-pc-b-9999": "DESKTOP-B",
      },
    });

    const pinia = createPinia();
    const wrapper = mount(App, {
      attachTo: document.body,
      global: { plugins: [pinia] },
    });
    await flushPromises();

    useLibraryStore(pinia).selectGame("hollow_knight");
    await flushPromises();

    // 1. 当前磁盘生效的 A 旧快照：带「当前生效」+「本机」徽标 + 格式化后的中文保护说明（不再露出 64 位长哈希）
    const cardA = wrapper.find('[data-testid="snapshot-card-ed91fb64aaaaaaaa"]');
    expect(cardA.find('[data-testid="active-head-pill-ed91fb64aaaaaaaa"]').text()).toBe("当前生效");
    expect(cardA.find('[data-testid="device-origin-pill-ed91fb64aaaaaaaa"]').text()).toContain("本机");
    expect(cardA.text()).toContain("恢复到 #8fe26ebe 前的保护快照");
    expect(cardA.text()).not.toContain("pre_restore before");

    // 2. B 的最新存档：带「分支最新」+「云端最新 (baidu)」+「来自 DESKTOP-B」徽标（不再露出 cloud_import）
    const cardB = wrapper.find('[data-testid="snapshot-card-8fe26ebebbbbbbbb"]');
    expect(cardB.find('[data-testid="branch-tip-pill-8fe26ebebbbbbbbb"]').text()).toBe("分支最新");
    expect(cardB.find('[data-testid="cloud-synced-pill-8fe26ebebbbbbbbb"]').text()).toContain("云端最新 (baidu)");
    expect(cardB.find('[data-testid="device-origin-pill-8fe26ebebbbbbbbb"]').text()).toContain("来自 DESKTOP-B");
    expect(cardB.text()).not.toContain("cloud_import");

    // 3. 顶部提示当前磁盘停留在历史快照，点击「切回分支最新」可一键触发恢复 B 最新档
    const banner = wrapper.find('[data-testid="head-behind-tip-banner"]');
    expect(banner.exists()).toBe(true);
    expect(banner.text()).toContain("来自 DESKTOP-B");
    await wrapper.find('[data-testid="restore-branch-tip-btn"]').trigger("click");
    await flushPromises();
    const confirmBtn = document.body.querySelector('[data-testid="vault-confirm-proceed-btn"]') as HTMLButtonElement | null;
    expect(confirmBtn).not.toBeNull();
    confirmBtn?.click();
    await flushPromises();
    expect(
      mockCtrl.invocations.some(
        (i) => i.cmd === "vault_restore_snapshot" && i.args?.snapshotId === "8fe26ebebbbbbbbb",
      ),
    ).toBe(true);

    wrapper.unmount();
  });
});
