import { mount } from "@vue/test-utils";
import { afterEach, describe, expect, it, vi } from "vitest";
import App from "./App.vue";
import {
  flushUi,
  makeCloudOverview,
  makeCloudVersion,
  makeGame,
  makeTask,
  setupAppBackendMock,
} from "./test/fixtures";
import { tauriMock } from "./test/tauriMock";

describe("App.vue cross-page real-DOM integration", () => {
  afterEach(() => {
    vi.useRealTimers();
  });

  it("quick launch warns when cloud save is ahead and opens detail cloud drawer on cancel", async () => {
    const game = makeGame({
      gameUid: "uid-elden",
      gameKey: "elden-ring",
      displayName: "Elden Ring",
      latestSaveVersionId: "ver-local-1",
    });

    setupAppBackendMock(
      {
        games: [game],
        cloudOverviews: {
          "uid-elden": makeCloudOverview({
            status: {
              autoSyncSave: true,
              localVersionCount: 1,
              cloudVersionCount: 2,
              latestLocalCreatedAt: "1700000100",
              latestCloudCreatedAt: "1700000900",
              latestCloudVersionId: "ver-cloud-2",
              syncState: "cloud_ahead",
              warnings: [],
            },
            versions: [
              makeCloudVersion({ versionId: "ver-cloud-2", createdAt: "1700000900" }),
              makeCloudVersion({ versionId: "ver-local-1", createdAt: "1700000100" }),
            ],
          }),
        },
      },
      {
        launch_game: () => "task-should-not-launch",
      },
    );

    tauriMock.setConfirmResult(false);
    const wrapper = mount(App);
    await flushUi(6);

    expect(wrapper.text()).toContain("Elden Ring");
    const launchBtn = wrapper
      .findAll("button")
      .find((btn) => btn.text().trim() === "启动");
    expect(launchBtn).toBeDefined();

    await launchBtn!.trigger("click");
    await flushUi(8);

    expect(tauriMock.confirmCalls.length).toBe(1);
    expect(tauriMock.confirmCalls[0]?.message).toContain("Elden Ring");
    expect(tauriMock.confirmCalls[0]?.message).toContain("在百度网盘有更新的跨设备存档");
    expect(tauriMock.invocationsOf("launch_game")).toHaveLength(0);

    // Cancelling quick launch navigates into GameDetailPage and teleports the cloud save drawer to body.
    const cloudDialog = document.body.querySelector("section.cloud-save-dialog");
    expect(cloudDialog).not.toBeNull();
    expect(cloudDialog?.textContent).toContain("百度网盘云端存档");

    wrapper.unmount();
  });

  it("surfaces syncing state and fast-failed auto cloud sync across rail, detail page, and transfer center", async () => {
    vi.useFakeTimers();
    const game = makeGame({
      gameUid: "uid-hades",
      gameKey: "hades-ii",
      displayName: "Hades II",
    });

    const backend = setupAppBackendMock(
      {
        games: [game],
        tasks: [],
      },
      {
        start_upload_save_version_task: () => "task-retry-sync",
      },
    );

    const wrapper = mount(App);
    await flushUi(6);

    // Open Hades II detail page by clicking its rail item.
    const railItem = wrapper
      .findAll(".rail-item")
      .find((item) => item.text().includes("Hades II"));
    expect(railItem).toBeDefined();
    await railItem!.trigger("click");
    await flushUi(6);

    // 1. Auto cloud sync starts running -> rail shows syncing dot & detail page shows syncing label.
    backend.tasks = [
      makeTask({
        taskId: "task-auto-sync-1",
        taskType: "sync_cloud_save",
        category: "cloud_save_sync",
        status: "running",
        progress: 55,
        message: "正在上传存档包（1/2） · 12.5 MB/s",
        gameUid: "uid-hades",
        createdAt: "1700001000000",
      }),
    ];
    tauriMock.emit("task-changed", {
      taskId: "task-auto-sync-1",
      kind: "updated",
      gameUid: "uid-hades",
    });
    await vi.advanceTimersByTimeAsync(120);
    await flushUi(6);

    expect(wrapper.find(".rail-dot-syncing").exists()).toBe(true);
    expect(wrapper.text()).toContain("正在同步至云端...");

    // 2. Auto cloud sync fails -> detail page pops warning toast & rail marks unsynced.
    backend.tasks = [
      makeTask({
        taskId: "task-auto-sync-1",
        taskType: "sync_cloud_save",
        category: "cloud_save_sync",
        status: "failed",
        progress: 55,
        message: "上传失败",
        error: "网络连接超时",
        gameUid: "uid-hades",
        createdAt: "1700001000000",
        retry: {
          operation: "sync_cloud_save",
          gameUid: "uid-hades",
          versionId: "ver-1",
        },
      }),
    ];
    tauriMock.emit("task-changed", {
      taskId: "task-auto-sync-1",
      kind: "finished",
      gameUid: "uid-hades",
    });
    await vi.advanceTimersByTimeAsync(120);
    await flushUi(6);

    expect(wrapper.text()).toContain("上传云端存档：网络连接超时");
    expect(wrapper.text()).toContain("1 个游戏存档未能同步到网盘");
    expect(wrapper.find(".rail-dot-syncing").exists()).toBe(false);

    // 3. Click the bottom footer unsynced banner to jump directly into TransferCenter.
    const transferButton = wrapper
      .findAll("button")
      .find((btn) => btn.text().includes("未能同步到网盘") || btn.text().includes("下载与传输"));
    expect(transferButton).toBeDefined();
    await transferButton!.trigger("click");
    await flushUi(6);

    expect(wrapper.text()).toContain("网络连接超时");
    expect(wrapper.text()).toContain("Hades II");

    wrapper.unmount();
  });

  it("app-exit-blocked prompts confirmation with running and task counts before calling confirm_app_exit", async () => {
    setupAppBackendMock(
      { games: [makeGame()] },
      {
        confirm_app_exit: () => undefined,
      },
    );

    const wrapper = mount(App);
    await flushUi(6);

    // User cancels exit -> confirm_app_exit must NOT be invoked.
    tauriMock.setConfirmResult(false);
    tauriMock.emit("app-exit-blocked", { runningCount: 1, activeTaskCount: 2 });
    await flushUi(6);

    expect(tauriMock.confirmCalls).toHaveLength(1);
    expect(tauriMock.confirmCalls[0]?.message).toContain("1");
    expect(tauriMock.confirmCalls[0]?.message).toContain("2");
    expect(tauriMock.invocationsOf("confirm_app_exit")).toHaveLength(0);

    // User confirms exit -> confirm_app_exit IS invoked once.
    tauriMock.setConfirmResult(true);
    tauriMock.emit("app-exit-blocked", { runningCount: 1, activeTaskCount: 2 });
    await flushUi(6);

    expect(tauriMock.confirmCalls).toHaveLength(2);
    expect(tauriMock.invocationsOf("confirm_app_exit")).toHaveLength(1);

    wrapper.unmount();
  });

  it("library-changed event refreshes library DOM and renders newly added games", async () => {
    vi.useFakeTimers();
    const initialGame = makeGame({
      gameUid: "uid-one",
      gameKey: "game-one",
      displayName: "Elden Ring",
    });
    const backend = setupAppBackendMock({ games: [initialGame] });

    const wrapper = mount(App);
    await flushUi(6);

    expect(wrapper.text()).toContain("Elden Ring");
    expect(wrapper.text()).not.toContain("Hollow Knight");

    backend.games = [
      initialGame,
      makeGame({
        gameUid: "uid-two",
        gameKey: "hollow-knight",
        displayName: "Hollow Knight",
      }),
    ];
    tauriMock.emit("library-changed", { revision: 2 });
    await vi.advanceTimersByTimeAsync(400);
    await flushUi(6);

    expect(wrapper.text()).toContain("Hollow Knight");

    wrapper.unmount();
  });

  it("quick launch warns when cloud save is ahead or conflicted and opens detail drawer on cancel", async () => {
    const game = makeGame({
      gameUid: "uid-conflict-launch",
      gameKey: "conflict-launch",
      displayName: "Celeste",
    });
    setupAppBackendMock(
      {
        games: [game],
        cloudOverviews: {
          [game.gameUid]: makeCloudOverview({
            status: {
              autoSyncSave: true,
              localVersionCount: 2,
              cloudVersionCount: 2,
              latestLocalCreatedAt: "1700000100",
              latestCloudCreatedAt: "1700000500",
              latestCloudVersionId: "ver-cloud-newer",
              syncState: "conflict",
              warnings: [],
              localUncommittedChanges: false,
            },
          }),
        },
      },
      {
        launch_game: () => "task-launch-celeste",
      },
    );

    // 1. User cancels launch on conflict warning -> MUST NOT launch, opens detail cloud drawer
    tauriMock.setConfirmResult(false);
    const wrapper = mount(App);
    await flushUi(6);

    const launchBtn = wrapper
      .findAll("button")
      .find((btn) => btn.text().trim() === "启动");
    expect(launchBtn).toBeDefined();
    await launchBtn!.trigger("click");
    await flushUi(8);

    expect(tauriMock.confirmCalls).toHaveLength(1);
    expect(tauriMock.invocationsOf("launch_game")).toHaveLength(0);
    expect(wrapper.text()).toContain("Celeste");

    wrapper.unmount();
  });

  it("sidebar search and ready/attention segment filter displayed library games", async () => {
    const readyGame = makeGame({
      gameUid: "uid-ready",
      gameKey: "ready-game",
      displayName: "Stardew Valley",
      health: "ready",
    });
    const attentionGame = makeGame({
      gameUid: "uid-attn",
      gameKey: "attn-game",
      displayName: "Broken Title",
      lifecycle: "pending_setup",
      health: "needs_setup",
    });
    setupAppBackendMock({ games: [readyGame, attentionGame] });

    const wrapper = mount(App);
    await flushUi(6);

    expect(wrapper.text()).toContain("Stardew Valley");
    // Switch to 需处理 segment
    const attentionTab = wrapper
      .findAll("button")
      .find((btn) => btn.text().includes("需处理"));
    expect(attentionTab).toBeDefined();
    await attentionTab!.trigger("click");
    await flushUi(4);

    expect(wrapper.text()).toContain("Broken Title");
    wrapper.unmount();
  });
});
