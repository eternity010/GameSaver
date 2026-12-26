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

const openDialogMock = vi.fn().mockResolvedValue(null);
vi.mock("@tauri-apps/plugin-dialog", () => ({
  open: (...args: unknown[]) => openDialogMock(...args),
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
import { APP_EVENTS } from "../../api/events";
import { useLibraryStore } from "../../stores/library";
import { useSettingsStore } from "../../stores/settings";

describe("Steam-Like Unified Game Library, In-Place Install & Cloud Version Lifecycle", () => {
  beforeEach(() => {
    mockCtrl.reset();
    localStorage.clear();
    openDialogMock.mockReset().mockResolvedValue(null);
    document.body.innerHTML = "";
    setActivePinia(createPinia());
  });

  afterEach(() => {
    document.body.innerHTML = "";
  });

  it("installs uninstalled managed game directly in-place from GameHero and manages cloud versions in GameEnvTab", async () => {
    let installed = false;
    mockCtrl.handlers.library_list_games = () => [
      {
        gameId: "dlsite-rj01234567",
        displayName: "救生员狂热",
        installRoot: "E:\\GameSaverLibrary\\dlsite-rj01234567",
        executableRel: "Game.exe",
        platformSource: "managed_body",
        platformAppId: null,
        activeBranch: "main",
        headSnapshotId: "snap-lg-1",
        hasActiveRule: true,
        localBodyPresent: installed,
        pendingSuggestionCount: 0,
        hasConflictBranch: false,
        updatedAt: 1735006000,
      },
    ];
    mockCtrl.handlers.vault_get_workbench = () => {
      const wb = structuredClone(makeSampleWorkbench("indie_mystery"));
      wb.game.game_id = "dlsite-rj01234567";
      wb.game.display_name = "救生员狂热";
      wb.game.platform_source = "managed_body";
      wb.game.install_root = "E:\\GameSaverLibrary\\dlsite-rj01234567";
      wb.game.executable_rel = "Game.exe";
      wb.localBodyPresent = installed;
      wb.workspaceDiff = installed ? wb.workspaceDiff : null;
      return wb;
    };
    mockCtrl.handlers.body_ext_install = (args) => {
      installed = true;
      return {
        install: {
          game_id: String(args?.gameId),
          version_id: String(args?.versionId),
          install_dir: "E:\\GameSaverLibrary\\dlsite-rj01234567",
          executable_rel: "Game.exe",
          extracted_files: 342,
          extracted_bytes: 860_000_000,
        },
        registeredInLibrary: false,
        ruleImported: true,
        savesRestored: true,
        safetySnapshotId: null,
      };
    };

    const pinia = createPinia();
    const wrapper = mount(App, {
      attachTo: document.body,
      global: { plugins: [pinia] },
    });
    await flushPromises();

    useSettingsStore(pinia).settings.managedLibraryRoot = "E:\\GameSaverLibrary";
    useLibraryStore(pinia).selectGame("dlsite-rj01234567");
    await flushPromises();

    // 1. 顶部 Hero 直接展示 Steam 风格蓝色「安装游戏 (400.5 MB)」，不跳转其它页面
    const heroInstallBtn = wrapper.find('[data-testid="hero-install-body-btn"]');
    expect(heroInstallBtn.exists()).toBe(true);
    expect(heroInstallBtn.text()).toContain("安装游戏");

    // 2. 运行中进度推送原地展示在工作台内
    mockCtrl.emit(APP_EVENTS.SYNC_TRANSFER_PROGRESS, {
      transferId: "tx-inplace-1",
      gameId: "dlsite-rj01234567",
      gameName: "救生员狂热",
      direction: "pull",
      kind: "body_install",
      phase: "downloading",
      stage: "正在下载纯净本体 (45%)",
      doneBytes: 180_000_000,
      totalBytes: 420_000_000,
      percent: 45,
      status: "running",
    });
    await flushPromises();
    expect(wrapper.find('[data-testid="workbench-install-progress"]').exists()).toBe(true);
    expect(wrapper.find('[data-testid="hero-install-body-btn"]').text()).toContain("45%");

    // 3. 点击原地安装 -> 完成后自动切换为绿色「启动游戏」
    mockCtrl.emit(APP_EVENTS.SYNC_TRANSFER_PROGRESS, {
      transferId: "tx-inplace-1",
      gameId: "dlsite-rj01234567",
      gameName: "救生员狂热",
      direction: "pull",
      kind: "body_install",
      phase: "done",
      stage: "纯净本体安装完成",
      doneBytes: 420_000_000,
      totalBytes: 420_000_000,
      percent: 100,
      status: "done",
    });
    await flushPromises();

    await wrapper.find('[data-testid="hero-install-body-btn"]').trigger("click");
    await flushPromises();
    expect(
      mockCtrl.invocations.some(
        (i) => i.cmd === "body_ext_install" && i.args?.gameId === "dlsite-rj01234567",
      ),
    ).toBe(true);
    expect(wrapper.find('[data-testid="launch-game-btn"]').exists()).toBe(true);

    // 4. 在「启动与环境」里可直接管理该游戏的云端本体版本（自定义目录安装、删旧版本）
    const envTab = wrapper.findAll("button").find((b) => b.text().includes("启动与环境"));
    envTab!.element.dispatchEvent(new MouseEvent("mousedown", { bubbles: true, button: 0 }));
    await envTab!.trigger("click");
    await flushPromises();

    expect(wrapper.find('[data-testid="game-cloud-body-section"]').exists()).toBe(true);
    const delBtn = wrapper.find('[data-testid="delete-version-btn-v-1735006000"]');
    expect(delBtn.exists()).toBe(true);
    await delBtn.trigger("click");
    await flushPromises();
    await delBtn.trigger("click");
    await flushPromises();
    expect(
      mockCtrl.invocations.some(
        (i) => i.cmd === "body_ext_delete_version" && i.args?.versionId === "v-1735006000",
      ),
    ).toBe(true);
    wrapper.unmount();
  });

  it("supports copy-import checkbox in AddOrScanDialog and migrate/uninstall lifecycle in GameEnvTab", async () => {
    mockCtrl.handlers.library_probe_paths = () => [
      {
        suggestedGameId: "dlsite-rj01234567",
        displayName: "救生员狂热",
        installRoot: "E:\\Downloads\\RJ01234567",
        executableRel: "Game.exe",
        platformSource: "local",
        platformAppId: null,
        identityBasis: "dlsite_rj_code",
        identityDetail: "DLsite RJ01234567",
        recognition: {
          tier: "l1_engine_plugin",
          confidence: 90,
          direct_activate: true,
          rule: {
            schema_version: 2,
            game_id: "dlsite-rj01234567",
            source: "engine_plugin",
            confidence: 90,
            scopes: [],
          },
          candidates_for_etw: [],
          explanations: ["RPG Maker MV 引擎直通"],
        },
      },
    ];
    const pinia = createPinia();
    const wrapper = mount(App, {
      attachTo: document.body,
      global: { plugins: [pinia] },
    });
    await flushPromises();

    useSettingsStore(pinia).settings.managedLibraryRoot = "D:\\GameSaverLibrary";
    useLibraryStore(pinia).openDialogWithDroppedPaths(["E:\\Downloads\\RJ01234567\\Game.exe"]);
    await flushPromises();

    const nameInput = document.body.querySelector<HTMLInputElement>(
      '[data-testid="preview-display-name-0"]',
    );
    const idInput = document.body.querySelector<HTMLInputElement>(
      '[data-testid="preview-game-id-0"]',
    );
    expect(nameInput?.value).toBe("救生员狂热");
    expect(idInput?.value).toBe("dlsite-rj01234567");
    nameInput!.value = "救生员狂热（中文版）";
    nameInput!.dispatchEvent(new Event("input"));
    idInput!.value = "lifeguard-custom-id";
    idInput!.dispatchEvent(new Event("input"));
    await flushPromises();

    const submitBtn = Array.from(document.body.querySelectorAll("button")).find((b) =>
      b.textContent?.includes("复制进统一库并纳管"),
    );
    submitBtn!.click();
    await flushPromises();

    const regCall = mockCtrl.invocations.find((i) => i.cmd === "library_register_games");
    const submittedItem = (
      regCall?.args?.items as Array<{
        gameId: string;
        displayName: string;
        importToManagedLibrary?: boolean;
      }>
    )[0];
    expect(submittedItem?.displayName).toBe("救生员狂热（中文版）");
    expect(submittedItem?.gameId).toBe("lifeguard-custom-id");
    expect(submittedItem?.importToManagedLibrary).toBe(true);

    const managedWb = structuredClone(makeSampleWorkbench("indie_mystery"));
    let migrated = false;
    mockCtrl.handlers.vault_get_workbench = () => {
      const wb = structuredClone(managedWb);
      if (migrated) {
        wb.game.platform_source = "managed_body";
        wb.game.install_root = "D:\\GameSaverLibrary\\indie_mystery";
      }
      return wb;
    };
    mockCtrl.handlers.library_migrate_to_managed = () => {
      migrated = true;
      return {
        ...managedWb.game,
        platform_source: "managed_body",
        install_root: "D:\\GameSaverLibrary\\indie_mystery",
      };
    };

    useLibraryStore(pinia).selectGame("indie_mystery");
    await flushPromises();

    const envTab = wrapper.findAll("button").find((b) => b.text().includes("启动与环境"));
    envTab!.element.dispatchEvent(new MouseEvent("mousedown", { bubbles: true, button: 0 }));
    await envTab!.trigger("click");
    await flushPromises();

    await wrapper.find('[data-testid="migrate-to-managed-btn"]').trigger("click");
    await flushPromises();
    expect(wrapper.find('[data-testid="storage-mode-badge"]').text()).toContain("统一单机托管库");

    const renameInput = wrapper.find('[data-testid="rename-game-input"]');
    await renameInput.setValue("独立神作");
    await wrapper.find('[data-testid="rename-game-btn"]').trigger("click");
    await flushPromises();
    expect(mockCtrl.invocations.find((i) => i.cmd === "library_rename_game")?.args).toEqual({
      gameId: "indie_mystery",
      displayName: "独立神作",
    });

    await wrapper.find('[data-testid="uninstall-managed-btn"]').trigger("click");
    await flushPromises();
    document.body
      .querySelector<HTMLButtonElement>('[data-testid="confirm-uninstall-managed-btn"]')!
      .click();
    await flushPromises();
    expect(mockCtrl.invocations.some((i) => i.cmd === "library_uninstall_managed_body")).toBe(true);
    wrapper.unmount();
  });

  it("partitions playable / uninstalled (managed + cloud Steam placeholder) / attention cleanly, supports overview sorting, and blocks empty snapshots", async () => {
    mockCtrl.handlers.library_list_games = () => [
      {
        gameId: "ready_game",
        displayName: "Zeta Ready",
        installRoot: "D:\\GameSaverLibrary\\ready_game",
        executableRel: "Game.exe",
        platformSource: "managed_body",
        platformAppId: null,
        activeBranch: "main",
        headSnapshotId: "snap-rdy-1",
        hasActiveRule: true,
        localBodyPresent: true,
        pendingSuggestionCount: 0,
        hasConflictBranch: false,
        updatedAt: 1735002999,
      },
      {
        gameId: "archived_rpg",
        displayName: "Alpha Archived RPG",
        installRoot: "D:\\GameSaverLibrary\\archived_rpg",
        executableRel: "Game.exe",
        platformSource: "managed_body",
        platformAppId: null,
        activeBranch: "main",
        headSnapshotId: "snap-arch-1",
        hasActiveRule: true,
        localBodyPresent: false,
        pendingSuggestionCount: 0,
        hasConflictBranch: false,
        updatedAt: 1735003000,
      },
      {
        gameId: "cloud_steam_uninstalled",
        displayName: "Cloud Steam Placeholder",
        installRoot: "",
        executableRel: "SteamGame.exe",
        platformSource: "steam",
        platformAppId: "888888",
        activeBranch: "main",
        headSnapshotId: null,
        hasActiveRule: true,
        localBodyPresent: false,
        pendingSuggestionCount: 0,
        hasConflictBranch: false,
        updatedAt: 1735003005,
      },
      {
        gameId: "missing_steam",
        displayName: "Moved Steam Game",
        installRoot: "Z:\\Missing\\SteamGame",
        executableRel: "Game.exe",
        platformSource: "steam",
        platformAppId: "999999",
        activeBranch: "main",
        headSnapshotId: "snap-stm-1",
        hasActiveRule: true,
        localBodyPresent: false,
        pendingSuggestionCount: 0,
        hasConflictBranch: false,
        updatedAt: 1735003001,
      },
    ];
    mockCtrl.handlers.vault_get_workbench = (args) => {
      const id = String(args?.gameId ?? "");
      const wb = structuredClone(makeSampleWorkbench("hollow_knight"));
      wb.game.game_id = id;
      wb.game.display_name = id;
      wb.game.platform_source = id === "archived_rpg" ? "managed_body" : "steam";
      wb.game.install_root =
        id === "cloud_steam_uninstalled" ? "" : id === "archived_rpg" ? "D:\\Lib\\a" : "Z:\\Missing";
      wb.localBodyPresent = false;
      wb.workspaceDiff = null;
      return wb;
    };

    const pinia = createPinia();
    const wrapper = mount(App, {
      attachTo: document.body,
      global: { plugins: [pinia] },
    });
    await flushPromises();

    const library = useLibraryStore(pinia);
    // 可启动(1) + 未安装(2: 托管已卸 + 云端 Steam 占位) + 待处理(1: 路径意外失联) === 全部(4)
    expect(library.playableCount).toBe(1);
    expect(library.uninstalledCount).toBe(2);
    expect(library.attentionCount).toBe(1);

    // 1. 进入平台默认位于「可启动」分类，仅展示可启动游戏
    expect(library.filter).toBe("playable");
    expect(library.filteredGames.map((g) => g.gameId)).toEqual(["ready_game"]);
    expect(wrapper.find('[data-testid="overview-uninstalled-section"]').exists()).toBe(false);

    // 2. 点击「游戏库总览」切换到全部视图：即使未安装游戏活跃时间更新，也默认沉底并独立分组展示
    await wrapper.find('[data-testid="rail-overview-all-btn"]').trigger("click");
    await flushPromises();
    expect(library.filter).toBe("all");
    expect(library.filteredGames.map((g) => g.gameId)).toEqual([
      "missing_steam",
      "ready_game",
      "cloud_steam_uninstalled",
      "archived_rpg",
    ]);
    expect(wrapper.find('[data-testid="overview-installed-grid"]').exists()).toBe(true);
    expect(wrapper.find('[data-testid="overview-uninstalled-section"]').exists()).toBe(true);

    // 3. 切换总览页排序（按名称 A-Z）且持久化：已安装游戏 A-Z 排在前，未安装游戏仍沉底且内部 A-Z 排序
    await wrapper.find('[data-testid="overview-sort-select"]').setValue("name");
    await flushPromises();
    expect(library.filteredGames.map((g) => g.gameId)).toEqual([
      "missing_steam",
      "ready_game",
      "archived_rpg",
      "cloud_steam_uninstalled",
    ]);
    expect(localStorage.getItem("gamesaver.v2.overviewSort")).toBe("name");

    // 侧栏「全部」视图下自动分成 待处理 / 可启动 / 未安装 三个独立可折叠分组
    expect(wrapper.find('[data-testid="rail-section-attention"]').exists()).toBe(true);
    expect(wrapper.find('[data-testid="rail-section-playable"]').exists()).toBe(true);
    expect(wrapper.find('[data-testid="rail-section-uninstalled"]').exists()).toBe(true);

    // 收藏置顶 ⭐：立刻升至侧栏「收藏」组与总览页首位，并持久化至 localStorage
    await wrapper.find('[data-testid="rail-fav-btn-ready_game"]').trigger("click");
    await flushPromises();
    expect(wrapper.find('[data-testid="rail-section-favorites"]').exists()).toBe(true);
    expect(library.filteredGames[0].gameId).toBe("ready_game");
    expect(JSON.parse(localStorage.getItem("gamesaver.v2.favoriteGameIds") ?? "[]")).toEqual([
      "ready_game",
    ]);

    // 折叠侧栏「未安装」分组并验证持久化
    await wrapper.find('[data-testid="rail-section-toggle-uninstalled"]').trigger("click");
    await flushPromises();
    expect(wrapper.find('[data-testid="rail-item-archived_rpg"]').exists()).toBe(false);
    await wrapper.find('[data-testid="rail-section-toggle-uninstalled"]').trigger("click");
    await flushPromises();
    expect(wrapper.find('[data-testid="rail-item-archived_rpg"]').exists()).toBe(true);

    // 取消收藏恢复正常顺序，继续校验筛选标签
    await wrapper.find('[data-testid="rail-fav-btn-ready_game"]').trigger("click");
    await flushPromises();

    await wrapper.find('[data-testid="rail-filter-uninstalled"]').trigger("click");
    await flushPromises();
    expect(library.filteredGames.map((g) => g.gameId)).toEqual([
      "archived_rpg",
      "cloud_steam_uninstalled",
    ]);

    // 点进云端 Steam 未安装占位项：显示「定位本机目录」而非路径失效告警
    library.selectGame("cloud_steam_uninstalled");
    await flushPromises();
    expect(wrapper.find('[data-testid="hero-locate-local-btn"]').exists()).toBe(true);
    expect(wrapper.find('[data-testid="banner-cloud-placeholder"]').exists()).toBe(true);

    // 点进原本已装但路径失效的 Steam 游戏：显示路径失效告警
    library.selectGame("missing_steam");
    await flushPromises();
    expect(wrapper.find('[data-testid="hero-missing-path-badge"]').exists()).toBe(true);
    expect(wrapper.find('[data-testid="banner-path-missing"]').exists()).toBe(true);
    expect(
      (wrapper.find('[data-testid="manual-snapshot-btn"]').element as HTMLButtonElement).disabled,
    ).toBe(true);
    wrapper.unmount();

    // 进入空「可启动」状态（新机仅同步了云端未安装游戏时）提供清晰引导与一键跳转
    const emptyPinia = createPinia();
    mockCtrl.handlers.library_list_games = () => [
      {
        gameId: "cloud_only_rpg",
        displayName: "Cloud Only RPG",
        installRoot: "",
        executableRel: "Game.exe",
        platformSource: "managed_body",
        platformAppId: null,
        activeBranch: "main",
        headSnapshotId: "snap-cloud-1",
        hasActiveRule: true,
        localBodyPresent: false,
        pendingSuggestionCount: 0,
        hasConflictBranch: false,
        updatedAt: 1735004000,
      },
    ];
    const emptyWrapper = mount(App, {
      attachTo: document.body,
      global: { plugins: [emptyPinia] },
    });
    await flushPromises();
    expect(useLibraryStore(emptyPinia).filter).toBe("playable");
    expect(emptyWrapper.find('[data-testid="overview-empty-filter"]').exists()).toBe(true);
    await emptyWrapper.find('[data-testid="overview-jump-uninstalled-btn"]').trigger("click");
    await flushPromises();
    expect(useLibraryStore(emptyPinia).filter).toBe("uninstalled");
    expect(emptyWrapper.find('[data-testid="overview-card-cloud_only_rpg"]').exists()).toBe(true);
    emptyWrapper.unmount();
  });

  it("refreshes both library list and active workbench immediately when retrying body install from notification center", async () => {
    let reinstalled = false;
    const defaultListGames = mockCtrl.handlers.library_list_games;
    mockCtrl.handlers.library_list_games = (args) => {
      const list = structuredClone(
        defaultListGames(args) as Array<{
          gameId: string;
          platformSource: string;
          localBodyPresent: boolean;
        }>,
      );
      const target = list.find((g) => g.gameId === "indie_mystery");
      if (target) {
        target.platformSource = "managed_body";
        target.localBodyPresent = reinstalled;
      }
      return list;
    };
    mockCtrl.handlers.vault_get_workbench = () => {
      const wb = structuredClone(makeSampleWorkbench("indie_mystery"));
      wb.game.platform_source = "managed_body";
      wb.localBodyPresent = reinstalled;
      return wb;
    };
    mockCtrl.handlers.body_ext_list_transfers = () => [
      {
        transferId: "tx-install-retry-1",
        gameId: "indie_mystery",
        gameName: "Indie Mystery",
        remoteId: "remote-1",
        kind: "body_install",
        direction: "pull",
        status: "interrupted",
        phase: "downloading",
        stage: "下载已中断，点击续传",
        percent: 50,
        doneBytes: 50 * 1024 * 1024,
        totalBytes: 100 * 1024 * 1024,
        speedBytesPerSec: 0,
        doneFiles: 0,
        totalFiles: 10,
        versionId: "v-1",
        archiveReady: false,
        stagingBytes: 50 * 1024 * 1024,
        uploadedParts: 0,
        totalParts: 0,
        errorMessage: null,
        canCancel: false,
        canRetry: true,
        canDiscard: true,
        createdAt: 1735005000,
        updatedAt: 1735005100,
      },
    ];
    mockCtrl.handlers.body_ext_retry_transfer = () => {
      reinstalled = true;
      return {
        transferId: "tx-install-retry-1",
        gameId: "indie_mystery",
        gameName: "Indie Mystery",
        remoteId: "remote-1",
        kind: "body_install",
        direction: "pull",
        status: "completed",
        phase: "done",
        stage: "纯净本体安装完成（10 个文件）",
        percent: 100,
        doneBytes: 100 * 1024 * 1024,
        totalBytes: 100 * 1024 * 1024,
        speedBytesPerSec: 0,
        doneFiles: 10,
        totalFiles: 10,
        versionId: "v-1",
        archiveReady: true,
        stagingBytes: 0,
        uploadedParts: 0,
        totalParts: 0,
        errorMessage: null,
        canCancel: false,
        canRetry: false,
        canDiscard: false,
        createdAt: 1735005000,
        updatedAt: 1735005200,
      };
    };

    const pinia = createPinia();
    const wrapper = mount(App, {
      attachTo: document.body,
      global: { plugins: [pinia] },
    });
    await flushPromises();

    const library = useLibraryStore(pinia);
    library.filter = "all";
    library.selectGame("indie_mystery");
    await flushPromises();
    expect(wrapper.find('[data-testid="rail-uninstalled-tag-indie_mystery"]').exists()).toBe(true);

    await wrapper.find('[data-testid="notification-center-btn"]').trigger("click");
    await flushPromises();
    await wrapper
      .find('[data-testid="notif-task-tx-install-retry-1"] [data-testid="task-retry-btn"]')
      .trigger("click");
    await flushPromises();

    expect(wrapper.find('[data-testid="rail-uninstalled-tag-indie_mystery"]').exists()).toBe(false);
    expect(
      useLibraryStore(pinia).games.find((g) => g.gameId === "indie_mystery")?.localBodyPresent,
    ).toBe(true);
    const wbCalls = mockCtrl.invocations.filter((i) => i.cmd === "vault_get_workbench");
    expect(wbCalls.length).toBeGreaterThanOrEqual(2);
    wrapper.unmount();
  });
});
