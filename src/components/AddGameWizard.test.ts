import { mount } from "@vue/test-utils";
import { afterEach, describe, expect, it, vi } from "vitest";
import AddGameWizard from "./AddGameWizard.vue";
import { createDefaultSaveScope, type SaveLearningResult } from "../domain/game";
import { flushUi, makeGame, makeSaveProfile, makeTask } from "../test/fixtures";
import { tauriMock } from "../test/tauriMock";

describe("AddGameWizard.vue real-DOM integration", () => {
  afterEach(() => {
    vi.useRealTimers();
  });

  it("drag-drops source folder, switches exe candidate, copies game, previews inferred draft, and confirms save profile", async () => {
    vi.useFakeTimers();

    const pendingGame = makeGame({
      gameUid: "uid-hades-new",
      gameKey: "hades",
      displayName: "Hades",
      lifecycle: "pending_setup",
      health: "needs_setup",
      saveProfileId: undefined,
    });
    const activeGame = {
      ...pendingGame,
      lifecycle: "active" as const,
      health: "ready" as const,
      saveProfileId: "profile-uid-hades-new",
    };

    const inferredResult: SaveLearningResult = {
      sessionId: "preview-1",
      changedFiles: [],
      scopeDrafts: [
        {
          scope: {
            ...createDefaultSaveScope("E:\\GameSaver\\games\\uid-hades-new\\saves", "managed_game"),
            confirmedFiles: ["Profile1.sav"],
            unknownFilePolicy: "ignore",
          },
          changedFiles: [],
          proposedFiles: ["Profile2.sav"],
          confidence: 70,
          evidenceLevel: "review",
          evidenceReason: "命中存档目录命名规则",
        },
      ],
      confidence: 70,
      notes: ["已按目录与文件名规则推断候选范围"],
      eventCaptureMode: "preview",
    };

    let copyTaskStatus: "running" | "success" = "running";
    let confirmed = false;

    tauriMock.mockCommands({
      get_pending_game_setup: () => ({
        game: null,
        session: null,
        validationOnly: false,
        taskId: null,
        taskType: null,
      }),
      inspect_add_game_source: () => ({
        sourcePath: "D:\\Games\\Hades",
        suggestedDisplayName: "Hades",
        selectedExecutable: "D:\\Games\\Hades\\Launcher.exe",
        candidates: [
          {
            path: "D:\\Games\\Hades\\Launcher.exe",
            relativePath: "Launcher.exe",
            score: 80,
          },
          {
            path: "D:\\Games\\Hades\\x64\\Hades.exe",
            relativePath: "x64/Hades.exe",
            score: 75,
          },
        ],
      }),
      start_add_game_task: () => "task-copy-hades",
      get_task: () =>
        makeTask({
          taskId: "task-copy-hades",
          taskType: "add_game",
          category: "maintenance",
          status: copyTaskStatus,
          progress: copyTaskStatus === "success" ? 100 : 45,
          message: copyTaskStatus === "success" ? "复制完成" : "正在复制本体文件",
          gameUid: pendingGame.gameUid,
          result: copyTaskStatus === "success" ? pendingGame : undefined,
        }),
      preview_save_scopes: () => inferredResult,
      confirm_save_profile: () => {
        confirmed = true;
        return makeSaveProfile(pendingGame.gameUid);
      },
      get_game: () => (confirmed ? activeGame : pendingGame),
    });

    const wrapper = mount(AddGameWizard);
    await flushUi(6);

    // 1. Native drag-drop triggers inspect_add_game_source and populates candidates.
    tauriMock.emitDragDrop({ type: "drop", paths: ["D:\\Games\\Hades"] });
    await flushUi(6);

    expect(tauriMock.invocationsOf("inspect_add_game_source")).toHaveLength(1);
    const candidateChips = wrapper.findAll(".exe-candidate-chip");
    expect(candidateChips).toHaveLength(2);

    // Switch executable candidate to x64/Hades.exe.
    const hadesChip = candidateChips.find((chip) => chip.text().includes("x64/Hades.exe"));
    expect(hadesChip).toBeDefined();
    await hadesChip!.trigger("click");
    await flushUi(2);

    // 2. Submit add form -> copying phase -> complete copy via task-changed.
    await wrapper.find("form.wizard-form").trigger("submit");
    await flushUi(4);

    const startCalls = tauriMock.invocationsOf("start_add_game_task");
    expect(startCalls).toHaveLength(1);
    expect(startCalls[0]?.args?.executablePath).toBe("D:\\Games\\Hades\\x64\\Hades.exe");
    expect(startCalls[0]?.args?.allowLargeSource).toBe(false);

    copyTaskStatus = "success";
    tauriMock.emit("task-changed", {
      taskId: "task-copy-hades",
      kind: "finished",
      gameUid: pendingGame.gameUid,
    });
    await vi.advanceTimersByTimeAsync(150);
    await flushUi(8);

    // 3. Ready step auto-ran preview_save_scopes and renders inferred candidate directory.
    expect(tauriMock.invocationsOf("preview_save_scopes")).toHaveLength(1);
    expect(wrapper.text()).toContain("已推断的候选目录");
    expect(wrapper.text()).toContain("saves");

    const editDraftBtn = wrapper
      .findAll("button")
      .find((btn) => btn.text().includes("查看并编辑这份初稿"));
    expect(editDraftBtn).toBeDefined();
    await editDraftBtn!.trigger("click");
    await flushUi(4);

    expect(wrapper.text()).toContain("只读推断 · 无写入证据");
    expect(wrapper.text()).toContain("Profile1.sav");

    // 4. Confirm save profile -> reaches completion screen and emits completed on back.
    const confirmBtn = wrapper
      .findAll("button")
      .find((btn) => btn.text().includes("确认并加入游戏库"));
    expect(confirmBtn).toBeDefined();
    await confirmBtn!.trigger("click");
    await flushUi(6);

    expect(tauriMock.invocationsOf("confirm_save_profile")).toHaveLength(1);
    expect(wrapper.text()).toContain("Hades 已加入游戏库");

    const doneBtn = wrapper
      .findAll("button")
      .find((btn) => btn.text().trim() === "返回游戏库");
    expect(doneBtn).toBeDefined();
    await doneBtn!.trigger("click");
    expect(wrapper.emitted("completed")).toHaveLength(1);

    wrapper.unmount();
  });

  it("intercepts large source warning in modal and retries start_add_game_task with allowLargeSource=true", async () => {
    vi.useFakeTimers();

    const pendingGame = makeGame({
      gameUid: "uid-big-game",
      gameKey: "big-rpg",
      displayName: "Big RPG",
      lifecycle: "pending_setup",
    });

    let addAttempt = 0;
    tauriMock.mockCommands({
      get_pending_game_setup: () => ({
        game: null,
        session: null,
        validationOnly: false,
        taskId: null,
        taskType: null,
      }),
      inspect_add_game_source: () => ({
        sourcePath: "D:\\Games\\BigRPG",
        suggestedDisplayName: "Big RPG",
        selectedExecutable: "D:\\Games\\BigRPG\\game.exe",
        candidates: [
          { path: "D:\\Games\\BigRPG\\game.exe", relativePath: "game.exe", score: 90 },
        ],
      }),
      start_add_game_task: () => {
        addAttempt += 1;
        return `task-big-${addAttempt}`;
      },
      get_task: (args) => {
        const id = String(args?.taskId ?? "");
        if (id === "task-big-1") {
          return makeTask({
            taskId: id,
            taskType: "add_game",
            category: "maintenance",
            status: "failed",
            progress: 10,
            message: "目录体积较大",
            error: "LARGE_SOURCE_REQUIRED:所选目录超过 3 GB（当前约 48.2 GB），确认继续复制？",
          });
        }
        return makeTask({
          taskId: id,
          taskType: "add_game",
          category: "maintenance",
          status: "success",
          progress: 100,
          message: "复制完成",
          gameUid: pendingGame.gameUid,
          result: pendingGame,
        });
      },
      preview_save_scopes: () => ({
        sessionId: "p-big",
        changedFiles: [],
        scopeDrafts: [],
        confidence: 0,
        notes: [],
        eventCaptureMode: "preview",
      }),
    });

    const wrapper = mount(AddGameWizard);
    await flushUi(6);

    tauriMock.emitDragDrop({ type: "drop", paths: ["D:\\Games\\BigRPG"] });
    await flushUi(6);

    await wrapper.find("form.wizard-form").trigger("submit");
    await vi.advanceTimersByTimeAsync(150);
    await flushUi(6);

    const largeModal = document.body.querySelector("section.confirm-dialog");
    expect(largeModal).not.toBeNull();
    expect(largeModal?.textContent).toContain("48.2 GB");

    const continueBtn = Array.from(largeModal!.querySelectorAll("button")).find((btn) =>
      btn.textContent?.includes("确认继续复制"),
    );
    expect(continueBtn).toBeDefined();
    continueBtn!.click();
    await vi.advanceTimersByTimeAsync(150);
    await flushUi(8);

    const calls = tauriMock.invocationsOf("start_add_game_task");
    expect(calls).toHaveLength(2);
    expect(calls[0]?.args?.allowLargeSource).toBe(false);
    expect(calls[1]?.args?.allowLargeSource).toBe(true);
    expect(wrapper.text()).toContain("Big RPG 的存档保护");

    wrapper.unmount();
  });

  it("cancels active learning session before discarding a pending game on abandon", async () => {
    vi.useFakeTimers();

    const pendingGame = makeGame({
      gameUid: "uid-abandon",
      gameKey: "abandon-me",
      displayName: "Abandon Me",
      lifecycle: "pending_setup",
    });

    const callOrder: string[] = [];
    tauriMock.mockCommands({
      get_pending_game_setup: () => ({
        game: pendingGame,
        session: {
          sessionId: "sess-live-1",
          gameUid: pendingGame.gameUid,
          rootPid: 4321,
          startedAt: "1700000000",
          status: "capturing",
        },
        validationOnly: false,
        taskId: null,
        taskType: null,
      }),
      cancel_save_learning: () => {
        callOrder.push("cancel_save_learning");
        return undefined;
      },
      discard_pending_game: () => {
        callOrder.push("discard_pending_game");
        return "task-discard-1";
      },
      get_task: () =>
        makeTask({
          taskId: "task-discard-1",
          taskType: "discard_pending_game",
          category: "maintenance",
          status: "success",
          progress: 100,
          message: "已清理临时游戏",
          gameUid: pendingGame.gameUid,
        }),
    });

    tauriMock.setConfirmResult(true);
    const wrapper = mount(AddGameWizard, { props: { gameUid: pendingGame.gameUid } });
    await flushUi(6);

    expect(wrapper.text()).toContain("PID 4321");

    const abandonBtn = wrapper
      .findAll("button")
      .find((btn) => btn.text().trim() === "放弃添加");
    expect(abandonBtn).toBeDefined();
    await abandonBtn!.trigger("click");
    await vi.advanceTimersByTimeAsync(150);
    await flushUi(8);

    expect(callOrder).toEqual(["cancel_save_learning", "discard_pending_game"]);
    expect(wrapper.emitted("back")).toHaveLength(1);

    wrapper.unmount();
  });

  it("review phase adopts proposed sibling saves, confirms save profile, and reaches done", async () => {
    const pendingGame = makeGame({
      gameUid: "uid-review-adopt",
      gameKey: "tyrano-game",
      displayName: "Tyrano VN",
      lifecycle: "pending_setup",
    });

    tauriMock.mockCommands({
      get_pending_game_setup: () => ({
        game: pendingGame,
        session: null,
        validationOnly: false,
        taskId: null,
        taskType: null,
      }),
      preview_save_scopes: () => ({
        sessionId: "preview-adopt",
        changedFiles: [],
        scopeDrafts: [
          {
            scope: {
              rootType: "managed_game",
              rootPath: pendingGame.managedPath,
              confirmedFiles: ["tyrano_data.sav"],
              includeDirectories: ["."],
              excludeExact: [],
              excludePatterns: ["*.log"],
              excludeDirectories: ["logs", "analytics"],
              unknownFilePolicy: "ignore",
              maxFileBytes: 10 * 1024 * 1024,
            },
            changedFiles: ["tyrano_data.sav"],
            proposedFiles: ["tyrano_quick_save.sav"],
            confidence: 80,
            evidenceLevel: "review",
            evidenceReason: "只读初稿",
          },
        ],
        confidence: 80,
        notes: ["目录里还有 1 个疑似存档、本次没有变化"],
        eventCaptureMode: "preview",
      }),
      confirm_save_profile: (args) => ({
        profileId: "profile-adopt",
        gameUid: pendingGame.gameUid,
        executableHash: "a".repeat(64),
        scopes: args?.scopes ?? [],
        detectionEvidence: ["snapshot_diff"],
        confidence: 80,
        enabled: true,
        keepVersions: 5,
        createdAt: "1700000000",
        updatedAt: "1700000000",
      }),
      get_game: () => ({ ...pendingGame, lifecycle: "active", saveProfileId: "profile-adopt" }),
    });

    const wrapper = mount(AddGameWizard, { props: { gameUid: pendingGame.gameUid } });
    await flushUi(8);

    const openDraftBtn = wrapper
      .findAll("button")
      .find((btn) => btn.text().includes("查看并编辑这份初稿"));
    expect(openDraftBtn).toBeDefined();
    await openDraftBtn!.trigger("click");
    await flushUi(4);

    expect(wrapper.text()).toContain("tyrano_quick_save.sav");
    const adoptAllBtn = wrapper
      .findAll("button")
      .find((btn) => btn.text().includes("全部纳入保护"));
    expect(adoptAllBtn).toBeDefined();
    await adoptAllBtn!.trigger("click");
    await flushUi(2);

    const confirmBtn = wrapper
      .findAll("button")
      .find((btn) => btn.text().includes("确认并加入游戏库"));
    expect(confirmBtn).toBeDefined();
    await confirmBtn!.trigger("click");
    await flushUi(8);

    const calls = tauriMock.invocationsOf("confirm_save_profile");
    expect(calls).toHaveLength(1);
    const submittedScopes = calls[0]?.args?.scopes as Array<{ confirmedFiles: string[] }>;
    expect(submittedScopes[0]?.confirmedFiles).toContain("tyrano_data.sav");
    expect(submittedScopes[0]?.confirmedFiles).toContain("tyrano_quick_save.sav");

    const backBtn = wrapper
      .findAll("button")
      .find((btn) => btn.text().includes("返回游戏库"));
    expect(backBtn).toBeDefined();
    await backBtn!.trigger("click");
    expect(wrapper.emitted("completed")).toHaveLength(1);

    wrapper.unmount();
  });

  it("finishes adding a pending game without save protection after user confirmation", async () => {
    const pendingGame = makeGame({
      gameUid: "uid-skip-save",
      gameKey: "skip-save-game",
      displayName: "Skip Save Game",
      lifecycle: "pending_setup",
    });

    tauriMock.mockCommands({
      get_pending_game_setup: () => ({
        game: pendingGame,
        session: null,
        validationOnly: false,
        taskId: null,
        taskType: null,
      }),
      preview_save_scopes: () => ({
        sessionId: "preview-empty",
        changedFiles: [],
        scopeDrafts: [],
        confidence: 0,
        notes: [],
        eventCaptureMode: "preview",
      }),
      finish_add_game_without_save_protection: () => ({
        ...pendingGame,
        lifecycle: "active",
        saveProtectionSkipped: true,
      }),
    });

    tauriMock.setConfirmResult(true);
    const wrapper = mount(AddGameWizard, { props: { gameUid: pendingGame.gameUid } });
    await flushUi(8);

    const skipBtn = wrapper
      .findAll("button")
      .find((btn) => btn.text().includes("暂不启用存档保护"));
    expect(skipBtn).toBeDefined();
    await skipBtn!.trigger("click");
    await flushUi(8);

    expect(tauriMock.invocationsOf("finish_add_game_without_save_protection")).toHaveLength(1);
    expect(wrapper.text()).toContain("此游戏未启用存档保护");
    const backBtn = wrapper
      .findAll("button")
      .find((btn) => btn.text().includes("返回游戏库"));
    expect(backBtn).toBeDefined();
    await backBtn!.trigger("click");
    expect(wrapper.emitted("completed")).toHaveLength(1);

    wrapper.unmount();
  });
});
