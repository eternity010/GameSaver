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
});
