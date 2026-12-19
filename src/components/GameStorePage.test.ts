import { mount } from "@vue/test-utils";
import { afterEach, describe, expect, it, vi } from "vitest";
import App from "../App.vue";
import GameStorePage from "./GameStorePage.vue";
import type { CloudGamePage } from "../api";
import {
  flushUi,
  makeCloudGameSummary,
  makeGame,
  makeTask,
  setupAppBackendMock,
} from "../test/fixtures";
import { tauriMock } from "../test/tauriMock";

describe("GameStorePage.vue real-DOM integration", () => {
  afterEach(() => {
    vi.useRealTimers();
  });

  it("renders store cards, paginates, refreshes, and emits install & deleteVersion from detail modal", async () => {
    const sekiro = makeCloudGameSummary({
      gameUid: "uid-sekiro",
      gameKey: "sekiro",
      displayName: "Sekiro",
      versionId: "body-v2",
      installed: false,
      versions: [
        {
          versionId: "body-v2",
          path: "/apps/GameSaver/games/sekiro/body/body-v2.zip",
          fsId: 2002,
          size: 200 * 1024 * 1024,
          packageSha256: "a".repeat(64),
          fileCount: 50,
          totalBytes: 400 * 1024 * 1024,
          createdAt: "1700002000",
          syncState: "synced",
          manifestVerified: true,
        },
        {
          versionId: "body-v1",
          path: "/apps/GameSaver/games/sekiro/body/body-v1.zip",
          fsId: 2001,
          size: 180 * 1024 * 1024,
          packageSha256: "b".repeat(64),
          fileCount: 45,
          totalBytes: 380 * 1024 * 1024,
          createdAt: "1700001000",
          syncState: "remote_only",
          manifestVerified: true,
        },
      ],
    });
    const armoredCore = makeCloudGameSummary({
      gameUid: "uid-ac6",
      gameKey: "armored-core",
      displayName: "Armored Core VI",
      installed: true,
    });

    const wrapper = mount(GameStorePage, {
      props: {
        games: [sekiro, armoredCore],
        pendingStoreUploadKeys: new Set<string>(),
        search: "",
        loading: false,
        loaded: true,
        syncing: false,
        loadError: "",
        installUid: "",
        installProgress: 0,
        installMessage: "",
        installError: "",
        installNotice: "",
        feedbackGameKey: "",
        page: 1,
        totalCount: 25,
        totalPages: 3,
        hasMore: true,
      },
    });
    await flushUi(4);

    expect(wrapper.text()).toContain("Sekiro");
    expect(wrapper.text()).toContain("Armored Core VI");

    // Clicking Refresh emits refresh.
    const refreshBtn = wrapper
      .findAll("button")
      .find((btn) => btn.text().trim() === "刷新");
    expect(refreshBtn).toBeDefined();
    await refreshBtn!.trigger("click");
    expect(wrapper.emitted("refresh")).toHaveLength(1);

    // Clicking page 2 emits pageChange(2).
    const pageTwoBtn = wrapper
      .findAll("nav button")
      .find((btn) => btn.text().trim() === "2");
    expect(pageTwoBtn).toBeDefined();
    await pageTwoBtn!.trigger("click");
    expect(wrapper.emitted("pageChange")).toEqual([[2]]);

    // Open Sekiro detail modal (teleported to body).
    const sekiroCard = wrapper
      .findAll("article")
      .find((card) => card.text().includes("Sekiro"));
    expect(sekiroCard).toBeDefined();
    await sekiroCard!.trigger("click");
    await flushUi(4);

    const dialog = document.body.querySelector("section.store-detail-dialog");
    expect(dialog).not.toBeNull();
    expect(dialog?.textContent).toContain("body-v2");
    expect(dialog?.textContent).toContain("body-v1");

    const installBtn = Array.from(dialog!.querySelectorAll("button")).find((btn) =>
      btn.textContent?.includes("下载并安装"),
    );
    expect(installBtn).toBeDefined();
    installBtn!.click();
    await flushUi(2);
    expect(wrapper.emitted("install")).toHaveLength(1);
    expect(wrapper.emitted("install")![0]?.[1]).toMatchObject({ versionId: "body-v2" });

    const deleteV1Btn = dialog!.querySelector(
      'button[aria-label="删除云端版本 body-v1"]',
    ) as HTMLButtonElement | null;
    expect(deleteV1Btn).not.toBeNull();
    deleteV1Btn!.click();
    await flushUi(2);
    expect(wrapper.emitted("deleteVersion")).toHaveLength(1);
    expect(wrapper.emitted("deleteVersion")![0]?.[1]).toMatchObject({ versionId: "body-v1" });

    wrapper.unmount();
  });

  it("App.vue store renders disk snapshot immediately while syncing live cloud list in background", async () => {
    vi.useFakeTimers();

    const snapshotGame = makeCloudGameSummary({
      gameUid: "uid-snap",
      gameKey: "snapshot-game",
      displayName: "Snapshot Game",
    });
    const liveGame = makeCloudGameSummary({
      gameUid: "uid-live",
      gameKey: "live-cloud-game",
      displayName: "Live Cloud Game",
    });

    let resolveLivePage!: (page: CloudGamePage) => void;
    const livePagePromise = new Promise<CloudGamePage>((resolve) => {
      resolveLivePage = resolve;
    });

    setupAppBackendMock(
      {
        games: [makeGame()],
        cachedCloudGames: {
          games: [snapshotGame],
          page: 1,
          pageSize: 9,
          totalCount: 1,
          totalPages: 1,
          hasMore: false,
        },
      },
      {
        list_cloud_games: () => livePagePromise,
      },
    );

    const wrapper = mount(App);
    await flushUi(6);

    const storeNavBtn = wrapper
      .findAll("button")
      .find((btn) => btn.text().trim() === "游戏商店");
    expect(storeNavBtn).toBeDefined();
    await storeNavBtn!.trigger("click");
    await flushUi(6);

    // Disk snapshot is immediately visible while live fetch is still pending.
    expect(wrapper.text()).toContain("Snapshot Game");

    resolveLivePage({
      games: [liveGame],
      page: 1,
      pageSize: 9,
      totalCount: 1,
      totalPages: 1,
      hasMore: false,
    });
    await flushUi(8);

    expect(wrapper.text()).toContain("Live Cloud Game");
    expect(wrapper.text()).not.toContain("Snapshot Game");

    wrapper.unmount();
  });

  it("App.vue store installs cloud game through task completion and refreshes local library", async () => {
    vi.useFakeTimers();

    const cloudGame = makeCloudGameSummary({
      gameUid: "uid-cloud-sekiro",
      gameKey: "sekiro",
      displayName: "Sekiro Cloud",
      versionId: "body-v1",
      installed: false,
    });

    let installStatus: "running" | "success" = "running";
    const backend = setupAppBackendMock(
      {
        games: [makeGame({ gameUid: "uid-existing", displayName: "Existing Game" })],
        cloudGamesPage: {
          games: [cloudGame],
          page: 1,
          pageSize: 9,
          totalCount: 1,
          totalPages: 1,
          hasMore: false,
        },
      },
      {
        install_cloud_game: () => "task-install-sekiro",
        get_task: () =>
          makeTask({
            taskId: "task-install-sekiro",
            taskType: "install_cloud_game",
            category: "body_transfer",
            status: installStatus,
            progress: installStatus === "success" ? 100 : 62,
            message: installStatus === "success" ? "安装完成" : "正在解压游戏本体",
            gameUid: cloudGame.gameUid,
          }),
      },
    );

    const wrapper = mount(App);
    await flushUi(6);

    // Switch to Store view.
    const storeNavBtn = wrapper
      .findAll("button")
      .find((btn) => btn.text().trim() === "游戏商店");
    await storeNavBtn!.trigger("click");
    await flushUi(6);

    // Open Sekiro Cloud detail modal and trigger install.
    const card = wrapper
      .findAll("article")
      .find((el) => el.text().includes("Sekiro Cloud"));
    expect(card).toBeDefined();
    await card!.trigger("click");
    await flushUi(4);

    const dialog = document.body.querySelector("section.store-detail-dialog");
    expect(dialog).not.toBeNull();
    const installBtn = Array.from(dialog!.querySelectorAll("button")).find((btn) =>
      btn.textContent?.includes("下载并安装"),
    );
    expect(installBtn).toBeDefined();
    installBtn!.click();
    await vi.advanceTimersByTimeAsync(120);
    await flushUi(6);

    expect(tauriMock.invocationsOf("install_cloud_game")).toHaveLength(1);
    expect(dialog?.textContent).toContain("62%");

    // Complete install task -> library refreshes and includes newly installed game.
    const listGamesBefore = tauriMock.invocationsOf("list_games").length;
    installStatus = "success";
    backend.games = [
      ...backend.games,
      makeGame({
        gameUid: cloudGame.gameUid,
        gameKey: cloudGame.gameKey,
        displayName: "Sekiro Cloud",
      }),
    ];
    tauriMock.emit("task-changed", {
      taskId: "task-install-sekiro",
      kind: "finished",
      gameUid: cloudGame.gameUid,
    });
    await vi.advanceTimersByTimeAsync(150);
    await flushUi(8);

    expect(tauriMock.invocationsOf("list_games").length).toBeGreaterThan(listGamesBefore);

    wrapper.unmount();
  });

  it("store detail modal selects non-latest version, deletes cloud version, and paginates", async () => {
    const multiVersionGame = makeCloudGameSummary({
      gameUid: "uid-multi-ver",
      gameKey: "multi-ver-game",
      displayName: "Multi Version RPG",
      versionId: "ver-latest",
      installed: true,
      versions: [
        {
          versionId: "ver-latest",
          createdAt: "1700000200",
          size: 2048,
          fileCount: 20,
          totalBytes: 4096,
          path: "/apps/GameSaver/games/multi-ver-game/body/ver-latest.zip",
          fsId: 101,
          packageSha256: "c".repeat(64),
          syncState: "remote_only",
          manifestVerified: true,
        },
        {
          versionId: "ver-older",
          createdAt: "1700000100",
          size: 1024,
          fileCount: 15,
          totalBytes: 3072,
          path: "/apps/GameSaver/games/multi-ver-game/body/ver-older.zip",
          fsId: 100,
          packageSha256: "d".repeat(64),
          syncState: "remote_only",
          manifestVerified: true,
        },
      ],
    });

    const wrapper = mount(GameStorePage, {
      props: {
        games: [multiVersionGame],
        pendingStoreUploadKeys: new Set<string>(),
        search: "",
        loading: false,
        loaded: true,
        syncing: false,
        loadError: "",
        installUid: "",
        installProgress: 0,
        installMessage: "",
        installError: "",
        installNotice: "",
        feedbackGameKey: "",
        page: 1,
        pageSize: 12,
        totalCount: 24,
        totalPages: 2,
        hasMore: true,
      },
    });
    await flushUi(4);

    // 1. 分页切换触发 pageChange(2)
    const page2Btn = wrapper
      .findAll("button")
      .find((btn) => btn.text().trim() === "2");
    expect(page2Btn).toBeDefined();
    await page2Btn!.trigger("click");
    expect(wrapper.emitted("pageChange")).toEqual([[2]]);

    // 2. 打开云端游戏详情弹窗，选中旧版本 ver-older 并点击删除
    const card = wrapper.find("article.steam-store-card");
    await card.trigger("click");
    await flushUi(4);

    const dialog = document.body.querySelector("section.store-detail-dialog");
    expect(dialog).not.toBeNull();
    const olderOption = dialog!.querySelector('article[aria-label="选择云端版本 ver-older"]') as HTMLElement | null;
    expect(olderOption).not.toBeNull();
    olderOption!.click();
    await flushUi(2);
    expect(dialog!.querySelector(".store-detail-selection")?.textContent).toContain("ver-older");

    const deleteBtn = dialog!.querySelector('button[aria-label="删除云端版本 ver-older"]') as HTMLButtonElement | null;
    expect(deleteBtn).not.toBeNull();
    deleteBtn!.click();
    await flushUi(2);

    const deletedEvents = wrapper.emitted("deleteVersion");
    expect(deletedEvents).toHaveLength(1);
    expect((deletedEvents![0]?.[1] as { versionId: string }).versionId).toBe("ver-older");

    wrapper.unmount();
  });
});
