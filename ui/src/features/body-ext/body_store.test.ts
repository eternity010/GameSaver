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
import BodyStoreDetailDialog from "./BodyStoreDetailDialog.vue";
import { useLibraryStore } from "../../stores/library";

describe("Dual-Track Managed Standalone Library & Cloud Body Store", () => {
  beforeEach(() => {
    mockCtrl.reset();
    document.body.innerHTML = "";
    setActivePinia(createPinia());
  });

  afterEach(() => {
    document.body.innerHTML = "";
  });

  it("renders Cloud Body Store cover cards, installs a game into unified library, and deletes a version", async () => {
    const pinia = createPinia();
    const wrapper = mount(App, {
      attachTo: document.body,
      global: { plugins: [pinia] },
    });
    await flushPromises();

    // 本体云库默认开启，可直接切换到商店视图
    useLibraryStore(pinia).setView("body_ext");
    await flushPromises();

    expect(mockCtrl.invocations.some((i) => i.cmd === "body_ext_list_store")).toBe(true);
    const indieCard = wrapper.find('[data-testid="store-card-indie_mystery"]');
    const dlsiteCard = wrapper.find('[data-testid="store-card-dlsite-rj01234567"]');
    expect(indieCard.exists()).toBe(true);
    expect(dlsiteCard.exists()).toBe(true);
    expect(indieCard.text()).toContain("已在游戏库");
    expect(dlsiteCard.text()).toContain("可下载");

    // 点击未安装游戏卡片打开详情弹窗并一键安装到统一单机库
    await dlsiteCard.trigger("click");
    await flushPromises();

    const detail = document.body.querySelector('[data-testid="body-store-detail-dialog"]');
    expect(detail).toBeTruthy();
    expect(detail!.textContent).toContain("救生员狂热");
    expect(detail!.textContent).toContain("D:\\GameSaverLibrary\\dlsite-rj01234567");

    detail!
      .querySelector<HTMLButtonElement>('[data-testid="store-install-body-btn"]')!
      .click();
    await flushPromises();

    const installCall = mockCtrl.invocations.find((i) => i.cmd === "body_ext_install");
    expect(installCall?.args).toEqual({
      remoteId: "remote-1",
      gameId: "dlsite-rj01234567",
      versionId: "v-1735006000",
      targetDir: null,
    });

    // 打开已有游戏的版本列表并通过二次确认删除历史版本
    await indieCard.trigger("click");
    await flushPromises();
    const indieDetail = document.body.querySelector('[data-testid="body-store-detail-dialog"]')!;
    const delBtn = indieDetail.querySelector<HTMLButtonElement>(
      '[data-testid="delete-version-v-1735001000"]',
    )!;
    delBtn.click();
    await flushPromises();
    expect(delBtn.textContent).toContain("确认删除");
    delBtn.click();
    await flushPromises();

    const delCall = mockCtrl.invocations.find((i) => i.cmd === "body_ext_delete_version");
    expect(delCall?.args).toEqual({
      remoteId: "remote-1",
      gameId: "indie_mystery",
      versionId: "v-1735001000",
    });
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
        identityBasis: "dlsite_work_code",
        identityDetail: "DLsite 作品号 RJ01234567",
        recognition: {
          tier: "l1_engine_plugin",
          confidence: 88,
          direct_activate: true,
          rule: {
            schema_version: 2,
            game_id: "dlsite-rj01234567",
            source: "engine_plugin",
            confidence: 88,
            scopes: [],
          },
          candidates_for_etw: [],
          explanations: ["RPG Maker 引擎直通"],
        },
      },
    ];

    const pinia = createPinia();
    const wrapper = mount(App, {
      attachTo: document.body,
      global: { plugins: [pinia] },
    });
    await flushPromises();

    // 1. 拖入本地单机游戏：可清晰看到并修改「游戏名称」和「Game ID」，同时默认勾选复制进统一托管库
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

    const checkbox = document.body.querySelector<HTMLInputElement>(
      '[data-testid="import-managed-checkbox"]',
    );
    expect(checkbox).toBeTruthy();
    expect(checkbox!.checked).toBe(true);

    const submitBtn = Array.from(document.body.querySelectorAll("button")).find((b) =>
      b.textContent?.includes("复制进统一库并纳管"),
    );
    expect(submitBtn).toBeTruthy();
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

    // 2. 在工作台「启动与环境」页将已有 local 单机游戏迁移复制到统一托管库，再测试托管副本安全卸载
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
    expect(envTab).toBeTruthy();
    envTab!.element.dispatchEvent(new MouseEvent("mousedown", { bubbles: true, button: 0 }));
    await envTab!.trigger("click");
    await flushPromises();

    await wrapper.find('[data-testid="migrate-to-managed-btn"]').trigger("click");
    await flushPromises();
    expect(mockCtrl.invocations.some((i) => i.cmd === "library_migrate_to_managed")).toBe(true);
    expect(wrapper.find('[data-testid="storage-mode-badge"]').text()).toContain("统一单机托管库");

    // 验证可在工作台内修改游戏显示名称
    const renameInput = wrapper.find('[data-testid="rename-game-input"]');
    await renameInput.setValue("独立神作");
    await wrapper.find('[data-testid="rename-game-btn"]').trigger("click");
    await flushPromises();
    const renameCall = mockCtrl.invocations.find((i) => i.cmd === "library_rename_game");
    expect(renameCall?.args).toEqual({ gameId: "indie_mystery", displayName: "独立神作" });

    // 点击「卸载本地本体释放空间」弹出 Reka AlertDialog 并确认卸载
    await wrapper.find('[data-testid="uninstall-managed-btn"]').trigger("click");
    await flushPromises();
    const confirm = document.body.querySelector('[data-testid="uninstall-managed-confirm-dialog"]');
    expect(confirm).toBeTruthy();
    confirm!
      .querySelector<HTMLButtonElement>('[data-testid="confirm-uninstall-managed-btn"]')!
      .click();
    await flushPromises();
    expect(mockCtrl.invocations.some((i) => i.cmd === "library_uninstall_managed_body")).toBe(true);
    wrapper.unmount();
  });

  it("preserves customTargetDir across version deletion and mounts no orphan overlay when card is null", async () => {
    let deletedV1 = false;
    const defaultListStore = mockCtrl.handlers.body_ext_list_store;
    mockCtrl.handlers.body_ext_list_store = (args) => {
      const cards = structuredClone(defaultListStore(args) as Array<{ gameId: string; versions: Array<{ version_id: string }> }>);
      if (deletedV1) {
        const indie = cards.find((c) => c.gameId === "indie_mystery");
        if (indie) {
          indie.versions = indie.versions.filter((v) => v.version_id !== "v-1735001000");
        }
      }
      return cards;
    };
    mockCtrl.handlers.body_ext_delete_version = () => {
      deletedV1 = true;
      return null;
    };

    const pinia = createPinia();
    const wrapper = mount(App, {
      attachTo: document.body,
      global: { plugins: [pinia] },
    });
    await flushPromises();

    useLibraryStore(pinia).setView("body_ext");
    await flushPromises();

    await wrapper.find('[data-testid="store-card-indie_mystery"]').trigger("click");
    await flushPromises();

    const targetInput = document.body.querySelector<HTMLInputElement>(
      '[data-testid="store-custom-target-input"]',
    )!;
    targetInput.value = "E:\\CustomInstall\\Indie";
    targetInput.dispatchEvent(new Event("input"));
    await flushPromises();

    const delBtn = document.body.querySelector<HTMLButtonElement>(
      '[data-testid="delete-version-v-1735001000"]',
    )!;
    delBtn.click();
    await flushPromises();
    delBtn.click();
    await flushPromises();

    expect(
      document.body.querySelector<HTMLInputElement>('[data-testid="store-custom-target-input"]')
        ?.value,
    ).toBe("E:\\CustomInstall\\Indie");
    wrapper.unmount();

    // open=true 且 card=null 时绝不可渲染孤儿全屏黑幕
    const orphanWrapper = mount(BodyStoreDetailDialog, {
      attachTo: document.body,
      props: { open: true, card: null, remoteId: "remote-1" },
      global: { plugins: [createPinia()] },
    });
    await flushPromises();
    expect(document.body.querySelector('[data-testid="body-store-detail-dialog"]')).toBeNull();
    expect(document.body.querySelector(".bg-black\\/75")).toBeNull();
    orphanWrapper.unmount();
  });

  it("partitions library cleanly into playable / uninstalled / attention and blocks empty snapshots", async () => {
    mockCtrl.handlers.library_list_games = () => [
      {
        gameId: "ready_game",
        displayName: "Ready Game",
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
        displayName: "Archived RPG",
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
      wb.game.display_name = id === "archived_rpg" ? "Archived RPG" : "Moved Steam Game";
      wb.game.platform_source = id === "archived_rpg" ? "managed_body" : "steam";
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
    // 三态严格互斥且完备：可启动(1) + 未安装(1) + 待处理(1) === 全部(3)
    expect(library.playableCount).toBe(1);
    expect(library.uninstalledCount).toBe(1);
    expect(library.attentionCount).toBe(1);
    expect(library.playableCount + library.uninstalledCount + library.attentionCount).toBe(
      library.games.length,
    );

    await wrapper.find('[data-testid="rail-filter-playable"]').trigger("click");
    await flushPromises();
    expect(library.filteredGames.map((g) => g.gameId)).toEqual(["ready_game"]);

    await wrapper.find('[data-testid="rail-filter-uninstalled"]').trigger("click");
    await flushPromises();
    expect(library.filteredGames.map((g) => g.gameId)).toEqual(["archived_rpg"]);
    expect(wrapper.find('[data-testid="rail-uninstalled-tag-archived_rpg"]').text()).toContain("未安装");

    await wrapper.find('[data-testid="rail-filter-attention"]').trigger("click");
    await flushPromises();
    expect(library.filteredGames.map((g) => g.gameId)).toEqual(["missing_steam"]);
    expect(wrapper.find('[data-testid="rail-missing-tag-missing_steam"]').text()).toContain("路径失效");

    // 再次点击当前激活筛选标签即取消筛选、恢复展示全部 3 款
    await wrapper.find('[data-testid="rail-filter-attention"]').trigger("click");
    await flushPromises();
    expect(library.filter).toBe("all");
    expect(library.filteredGames.length).toBe(3);

    // 打开已卸载托管游戏：展示云端归档提示与重装入口，禁用手动快照且不展示工作区改动条
    library.selectGame("archived_rpg");
    await flushPromises();
    expect(wrapper.find('[data-testid="hero-uninstalled-badge"]').exists()).toBe(true);
    expect(wrapper.find('[data-testid="reinstall-from-store-btn"]').exists()).toBe(true);
    expect(wrapper.find('[data-testid="banner-body-uninstalled"]').exists()).toBe(true);
    expect(wrapper.find('[data-testid="banner-workspace-diff"]').exists()).toBe(false);
    expect(
      (wrapper.find('[data-testid="manual-snapshot-btn"]').element as HTMLButtonElement).disabled,
    ).toBe(true);

    // 打开路径失效的非托管游戏：展示路径失效警告与重绑目录入口
    library.selectGame("missing_steam");
    await flushPromises();
    expect(wrapper.find('[data-testid="hero-missing-path-badge"]').exists()).toBe(true);
    expect(wrapper.find('[data-testid="rebind-missing-root-btn"]').exists()).toBe(true);
    expect(wrapper.find('[data-testid="banner-path-missing"]').exists()).toBe(true);
    wrapper.unmount();
  });

  it("hydrates cached cards immediately via SWR, applies live cover://updated events, and paginates > 12 items", async () => {
    const makeCard = (idx: number) => ({
      gameId: `cloud-game-${String(idx).padStart(2, "0")}`,
      displayName: `Cloud Game ${String(idx).padStart(2, "0")}`,
      executableRel: "Game.exe",
      latestVersionId: `v-${idx}`,
      latestArchiveBytes: 100_000_000 + idx * 1000,
      latestTotalRawBytes: 200_000_000,
      latestFileCount: 50 + idx,
      latestCreatedAt: 1735010000 - idx,
      versionCount: 1,
      versions: [],
      inLocalLibrary: false,
      localBodyPresent: false,
      localInstallRoot: null,
      cover: null,
    });

    const cachedCards = [makeCard(1), makeCard(2)];
    const fullRemoteCards = Array.from({ length: 15 }, (_, i) => makeCard(i + 1));

    let resolveRemoteList!: (cards: ReturnType<typeof makeCard>[]) => void;
    mockCtrl.handlers.body_ext_get_cached_store = () => cachedCards;
    mockCtrl.handlers.body_ext_list_store = () =>
      new Promise((resolve) => {
        resolveRemoteList = resolve;
      });

    const pinia = createPinia();
    const wrapper = mount(App, {
      attachTo: document.body,
      global: { plugins: [pinia] },
    });
    await flushPromises();

    // 切换到本体云库：在远端列表尚未返回前，已通过 SWR 瞬时渲染本地缓存卡片
    useLibraryStore(pinia).setView("body_ext");
    await flushPromises();

    expect(wrapper.find('[data-testid="store-card-cloud-game-01"]').exists()).toBe(true);
    expect(wrapper.find('[data-testid="store-card-cloud-game-02"]').exists()).toBe(true);
    expect(wrapper.find('[data-testid="store-refresh-btn"]').text()).toContain("同步索引中");

    // 远端 15 款游戏返回后：首页展示前 12 款并显示分页条
    resolveRemoteList(fullRemoteCards);
    await flushPromises();

    expect(wrapper.findAll('[data-testid^="store-card-"]').length).toBe(12);
    expect(wrapper.find('[data-testid="store-card-cloud-game-12"]').exists()).toBe(true);
    expect(wrapper.find('[data-testid="store-card-cloud-game-13"]').exists()).toBe(false);
    expect(wrapper.find('[data-testid="store-pagination"]').text()).toContain("共 15 款 · 第 1 / 2 页");

    // 后台批量封面拉取推送 cover://updated：对应卡片封面立即无刷更新
    mockCtrl.emit("cover://updated", {
      gameId: "cloud-game-01",
      cover: {
        dataUrl: "data:image/png;base64,iVBORw0KGgoLiveCover==",
        source: "custom",
      },
    });
    await flushPromises();
    const cardImg = wrapper.find('[data-testid="store-card-cloud-game-01"] img');
    expect(cardImg.exists()).toBe(true);
    expect(cardImg.attributes("src")).toBe("data:image/png;base64,iVBORw0KGgoLiveCover==");

    // 翻至第 2 页显示剩余 3 款
    await wrapper.find('[data-testid="store-next-page-btn"]').trigger("click");
    await flushPromises();
    expect(wrapper.findAll('[data-testid^="store-card-"]').length).toBe(3);
    expect(wrapper.find('[data-testid="store-card-cloud-game-15"]').exists()).toBe(true);
    expect(wrapper.find('[data-testid="store-pagination"]').text()).toContain("第 2 / 2 页");

    // 搜索自动重置到第 1 页并隐藏分页条
    await wrapper.find('[data-testid="store-search-input"]').setValue("Cloud Game 01");
    await flushPromises();
    expect(wrapper.findAll('[data-testid^="store-card-"]').length).toBe(1);
    expect(wrapper.find('[data-testid="store-pagination"]').exists()).toBe(false);

    // 点击「刷新商店」显式传 forceRefresh: true 强制重建索引
    mockCtrl.handlers.body_ext_list_store = () => fullRemoteCards;
    await wrapper.find('[data-testid="store-refresh-btn"]').trigger("click");
    await flushPromises();
    const refreshCalls = mockCtrl.invocations.filter((i) => i.cmd === "body_ext_list_store");
    expect(refreshCalls[refreshCalls.length - 1]?.args).toEqual({
      remoteId: "remote-1",
      forceRefresh: true,
    });
    wrapper.unmount();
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

    useLibraryStore(pinia).selectGame("indie_mystery");
    await flushPromises();
    expect(wrapper.find('[data-testid="rail-uninstalled-tag-indie_mystery"]').exists()).toBe(true);

    // 停留在工作台原地，打开右上角通知中心点击续传安装
    await wrapper.find('[data-testid="notification-center-btn"]').trigger("click");
    await flushPromises();
    await wrapper
      .find('[data-testid="notif-task-tx-install-retry-1"] [data-testid="task-retry-btn"]')
      .trigger("click");
    await flushPromises();

    // 侧栏未安装标记消失，且当前打开的工作台已即时重载为 localBodyPresent=true
    expect(wrapper.find('[data-testid="rail-uninstalled-tag-indie_mystery"]').exists()).toBe(false);
    expect(useLibraryStore(pinia).games.find((g) => g.gameId === "indie_mystery")?.localBodyPresent).toBe(true);
    const wbCalls = mockCtrl.invocations.filter((i) => i.cmd === "vault_get_workbench");
    expect(wbCalls.length).toBeGreaterThanOrEqual(2);
    wrapper.unmount();
  });
});
