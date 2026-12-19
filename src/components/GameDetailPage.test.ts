import { mount } from "@vue/test-utils";
import { describe, expect, it } from "vitest";
import GameDetailPage from "./GameDetailPage.vue";
import {
  flushUi,
  makeCloudOverview,
  makeCloudVersion,
  makeGame,
  makeGameDetailView,
  makeSaveVersionSummary,
  makeTask,
  setupAppBackendMock,
} from "../test/fixtures";
import { tauriMock } from "../test/tauriMock";

function findButtonByText(root: ParentNode, text: string): HTMLButtonElement | undefined {
  return Array.from(root.querySelectorAll("button")).find((btn) =>
    btn.textContent?.includes(text),
  ) as HTMLButtonElement | undefined;
}

describe("GameDetailPage component robustness", () => {
  it("protects destructive actions with confirm dialogs, blocks deleting current baseline, and surfaces backend errors without faking success", async () => {
    const game = makeGame({
      gameUid: "uid-hollow",
      gameKey: "hollow-knight",
      displayName: "Hollow Knight",
      latestSaveVersionId: "ver-current",
    });
    const currentVer = makeSaveVersionSummary({
      versionId: "ver-current",
      createdAt: "1700000200",
      isCurrent: true,
    });
    const olderVer = makeSaveVersionSummary({
      versionId: "ver-older",
      createdAt: "1700000100",
      isCurrent: false,
    });

    const backend = setupAppBackendMock(
      {
        games: [game],
        details: {
          [game.gameUid]: makeGameDetailView(game, {
            versions: [currentVer, olderVer],
          }),
        },
        cloudOverviews: {
          [game.gameUid]: makeCloudOverview(),
        },
      },
      {
        delete_save_version: () => {
          backend.taskDetails["task-del-ver"] = makeTask({
            taskId: "task-del-ver",
            taskType: "delete_save_version",
            status: "success",
            progress: 100,
            message: "保存版本已删除",
            gameUid: game.gameUid,
          });
          return "task-del-ver";
        },
        uninstall_game_body: () => "task-uninstall",
        remove_game_from_library: () => {
          throw new Error("游戏目录文件被占用，无法删除");
        },
      },
    );

    const wrapper = mount(GameDetailPage, {
      props: { game },
      attachTo: document.body,
    });
    await flushUi(8);

    // 1. Current baseline version's delete button MUST be disabled
    const rows = wrapper.findAll("article.version-row");
    expect(rows.length).toBe(2);
    const currentDeleteBtn = rows[0].find("button.danger-button");
    const olderDeleteBtn = rows[1].find("button.danger-button");
    expect(currentDeleteBtn.attributes("disabled")).toBeDefined();
    expect(olderDeleteBtn.attributes("disabled")).toBeUndefined();

    // 2. Cancelling delete confirmation makes ZERO calls to delete_save_version
    tauriMock.setConfirmHandler(() => false);
    await olderDeleteBtn.trigger("click");
    await flushUi(4);
    expect(tauriMock.invocationsOf("delete_save_version")).toHaveLength(0);

    // 3. Confirming delete invokes delete_save_version with exact versionId
    tauriMock.setConfirmHandler(() => true);
    await olderDeleteBtn.trigger("click");
    await flushUi(8);
    expect(tauriMock.invocationsOf("delete_save_version")).toHaveLength(1);
    expect(tauriMock.invocationsOf("delete_save_version")[0].args).toEqual({
      gameUid: game.gameUid,
      versionId: "ver-older",
    });

    // 4. Manage menu -> uninstall & remove: cancelling makes ZERO backend calls
    tauriMock.setConfirmHandler(() => false);
    await wrapper.find('button[aria-label="管理游戏"]').trigger("click");
    await flushUi(2);
    const uninstallBtn = findButtonByText(wrapper.element, "卸载游戏本体");
    expect(uninstallBtn).toBeTruthy();
    uninstallBtn!.click();
    await flushUi(4);
    expect(tauriMock.invocationsOf("uninstall_game_body")).toHaveLength(0);

    // 5. Confirming remove when backend throws must NOT emit back/refresh and must display error alert
    tauriMock.setConfirmHandler(() => true);
    await wrapper.find('button[aria-label="管理游戏"]').trigger("click");
    await flushUi(2);
    const removeBtn = findButtonByText(wrapper.element, "彻底删除游戏");
    expect(removeBtn).toBeTruthy();
    removeBtn!.click();
    await flushUi(6);

    expect(tauriMock.invocationsOf("remove_game_from_library")).toHaveLength(1);
    expect(wrapper.emitted("back")).toBeUndefined();
    expect(wrapper.find(".error-message").text()).toContain("游戏目录文件被占用");

    // 6. Once backend succeeds, remove emits both refresh and back
    tauriMock.mockCommands({ remove_game_from_library: () => null });
    await wrapper.find('button[aria-label="管理游戏"]').trigger("click");
    await flushUi(2);
    findButtonByText(wrapper.element, "彻底删除游戏")!.click();
    await flushUi(6);
    expect(wrapper.emitted("refresh")).toBeTruthy();
    expect(wrapper.emitted("back")).toBeTruthy();

    wrapper.unmount();
  });

  it("prevents double-click re-entrancy while busy and locks save/body controls when game is running", async () => {
    const game = makeGame({ gameUid: "uid-busy", displayName: "Celeste" });
    let resolveRestoreTask!: (taskId: string) => void;

    const backend = setupAppBackendMock(
      {
        games: [game],
        details: {
          [game.gameUid]: makeGameDetailView(game, {
            versions: [
              makeSaveVersionSummary({ versionId: "ver-2", createdAt: "1700000200", isCurrent: true }),
              makeSaveVersionSummary({ versionId: "ver-1", createdAt: "1700000100", isCurrent: false }),
            ],
          }),
        },
      },
      {
        restore_save_version: () =>
          new Promise<string>((resolve) => {
            resolveRestoreTask = resolve;
          }),
      },
    );

    const wrapper = mount(GameDetailPage, {
      props: { game },
      attachTo: document.body,
    });
    await flushUi(8);

    // Click restore twice rapidly while first IPC call is still in-flight
    const restoreBtn = findButtonByText(wrapper.findAll("article.version-row")[1].element, "恢复");
    expect(restoreBtn).toBeTruthy();
    restoreBtn!.click();
    await flushUi(1);
    restoreBtn!.click();
    await flushUi(2);

    // Must invoke restore_save_version ONLY ONCE and disable launch/restore controls
    expect(tauriMock.invocationsOf("restore_save_version")).toHaveLength(1);
    expect(restoreBtn!.disabled).toBe(true);
    expect(wrapper.find("button.steam-play-cta").attributes("disabled")).toBeDefined();

    // Finish restore task cleanly
    backend.taskDetails["task-restore"] = makeTask({
      taskId: "task-restore",
      taskType: "restore_save_version",
      status: "success",
      progress: 100,
      message: "保存版本恢复完成",
      gameUid: game.gameUid,
    });
    resolveRestoreTask("task-restore");
    await flushUi(8);
    expect(restoreBtn!.disabled).toBe(false);

    // Now simulate running game runtime -> controls must lock and CTA displays 运行中
    backend.runtimes[game.gameUid] = {
      gameUid: game.gameUid,
      status: "running",
      pid: 9999,
      startedAt: "1700000300",
    };
    backend.details[game.gameUid] = makeGameDetailView(game, {
      runtime: backend.runtimes[game.gameUid],
      versions: [
        makeSaveVersionSummary({ versionId: "ver-2", createdAt: "1700000200", isCurrent: true }),
        makeSaveVersionSummary({ versionId: "ver-1", createdAt: "1700000100", isCurrent: false }),
      ],
    });
    await tauriMock.emit("runtime-changed", { gameUid: game.gameUid });
    await flushUi(8);

    const playCta = wrapper.find("button.steam-play-cta");
    expect(playCta.text()).toContain("运行中");
    expect(playCta.attributes("disabled")).toBeDefined();
    expect(wrapper.find('button[aria-label="修改游戏名称"]').attributes("disabled")).toBeDefined();
    const restoreBtnAfter = findButtonByText(
      wrapper.findAll("article.version-row")[1].element,
      "恢复",
    );
    expect(restoreBtnAfter!.disabled).toBe(true);

    wrapper.unmount();
  });

  it("handles body update dialog, scopes keep-limit & prune, body ZIP upload/delete, inline rename, and cloud drawer actions", async () => {
    const game = makeGame({ gameUid: "uid-tabs", displayName: "Hades" });
    const cloudVer = makeCloudVersion({
      versionId: "ver-cloud-9",
      createdAt: "1700000900",
      deviceName: "LAPTOP-A",
    });

    const backend = setupAppBackendMock(
      {
        games: [game],
        details: {
          [game.gameUid]: makeGameDetailView(game, {
            versions: [
              makeSaveVersionSummary({ versionId: "v3", createdAt: "1700000300", isCurrent: true }),
              makeSaveVersionSummary({ versionId: "v2", createdAt: "1700000200", isCurrent: false }),
              makeSaveVersionSummary({ versionId: "v1", createdAt: "1700000100", isCurrent: false }),
            ],
            bodyVersions: [
              {
                versionId: "body-zip-1",
                gameUid: game.gameUid,
                createdAt: "1700000250",
                archivePath: "",
                fileCount: 25,
                totalBytes: 10 * 1024 * 1024,
                packagePath: "E:\\GameSaver\\body-packages\\uid-tabs\\body-zip-1.zip",
                packageSize: 5 * 1024 * 1024,
                sha256: "c".repeat(64),
                excludedItems: ["saves"],
                uploadStatus: "local_only",
              },
            ],
          }),
        },
        cloudOverviews: {
          [game.gameUid]: makeCloudOverview({
            status: {
              autoSyncSave: true,
              localVersionCount: 3,
              cloudVersionCount: 1,
              latestLocalCreatedAt: "1700000300",
              latestCloudCreatedAt: "1700000900",
              latestCloudVersionId: "ver-cloud-9",
              syncState: "cloud_ahead",
              warnings: [],
            },
            versions: [cloudVer],
          }),
        },
      },
      {
        rename_game: (args) => ({ ...game, displayName: String(args?.newDisplayName ?? "") }),
        update_game_body: () => {
          backend.taskDetails["task-upd"] = makeTask({
            taskId: "task-upd",
            taskType: "update_game_body",
            status: "success",
            progress: 100,
            message: "更新完成",
            gameUid: game.gameUid,
          });
          return "task-upd";
        },
        update_save_profile_keep_versions: (args) => {
          const profile = backend.details[game.gameUid].saveProfile;
          if (profile) profile.keepVersions = Number(args?.keepVersions ?? 5);
          return null;
        },
        prune_save_versions: () => {
          backend.taskDetails["task-prune"] = makeTask({
            taskId: "task-prune",
            taskType: "prune_save_versions",
            status: "success",
            progress: 100,
            message: "清理完成",
            gameUid: game.gameUid,
          });
          return "task-prune";
        },
        upload_game_body_package: () => {
          backend.taskDetails["task-up-body"] = makeTask({
            taskId: "task-up-body",
            taskType: "upload_game_body_package",
            status: "success",
            progress: 100,
            message: "上传完成",
            gameUid: game.gameUid,
          });
          return "task-up-body";
        },
        delete_game_body_package: () => {
          backend.taskDetails["task-del-body"] = makeTask({
            taskId: "task-del-body",
            taskType: "delete_game_body_package",
            status: "success",
            progress: 100,
            message: "已删除",
            gameUid: game.gameUid,
          });
          return "task-del-body";
        },
        start_restore_cloud_save_task: () => {
          backend.taskDetails["task-cloud-restore"] = makeTask({
            taskId: "task-cloud-restore",
            taskType: "restore_cloud_save",
            status: "success",
            progress: 100,
            message: "云端存档已还原",
            gameUid: game.gameUid,
          });
          return "task-cloud-restore";
        },
        delete_cloud_save_version: () => null,
      },
    );

    const wrapper = mount(GameDetailPage, {
      props: { game },
      attachTo: document.body,
    });
    await flushUi(8);

    // 1. Inline rename rejects empty string and submits valid new name
    await wrapper.find('button[aria-label="修改游戏名称"]').trigger("click");
    await flushUi(2);
    await wrapper.find("input.detail-rename-input").setValue("   ");
    await wrapper.find('button[aria-label="保存名称"]').trigger("click");
    await flushUi(2);
    expect(wrapper.find(".detail-rename-error").text()).toContain("不能为空");
    expect(tauriMock.invocationsOf("rename_game")).toHaveLength(0);

    await wrapper.find("input.detail-rename-input").setValue("Hades II");
    await wrapper.find('button[aria-label="保存名称"]').trigger("click");
    await flushUi(4);
    expect(tauriMock.invocationsOf("rename_game")).toHaveLength(1);
    expect(wrapper.find("h1").text()).toContain("Hades II");

    // 2. Update game body: cancel confirm -> 0 calls; confirm -> invokes update_game_body
    tauriMock.setOpenDialogHandler(() => "D:\\Downloads\\Hades-v2");
    tauriMock.setConfirmHandler(() => false);
    await wrapper.find('button[aria-label="管理游戏"]').trigger("click");
    await flushUi(2);
    findButtonByText(wrapper.element, "更新游戏本体")!.click();
    await flushUi(6);
    expect(tauriMock.invocationsOf("update_game_body")).toHaveLength(0);

    tauriMock.setConfirmHandler(() => true);
    await wrapper.find('button[aria-label="管理游戏"]').trigger("click");
    await flushUi(2);
    findButtonByText(wrapper.element, "更新游戏本体")!.click();
    await flushUi(8);
    expect(tauriMock.invocationsOf("update_game_body")).toHaveLength(1);
    expect(tauriMock.invocationsOf("update_game_body")[0].args).toEqual({
      gameUid: game.gameUid,
      sourcePath: "D:\\Downloads\\Hades-v2",
    });

    // 3. Switch to Scopes tab -> change keep limit to 1 -> prune old versions
    findButtonByText(wrapper.element, "存档目录与策略")!.click();
    await flushUi(4);
    const select = wrapper.find('select[aria-label="保留保存版本数量"]');
    await select.setValue("1");
    await flushUi(6);
    expect(tauriMock.invocationsOf("update_save_profile_keep_versions")[0].args).toEqual({
      gameUid: game.gameUid,
      keepVersions: 1,
    });
    const pruneBtn = findButtonByText(wrapper.element, "立即清理")!;
    expect(pruneBtn.disabled).toBe(false);
    pruneBtn.click();
    await flushUi(8);
    expect(tauriMock.invocationsOf("prune_save_versions")[0].args).toEqual({
      gameUid: game.gameUid,
      keepVersions: 1,
    });

    // 4. Switch to Body tab -> upload local ZIP and delete local ZIP
    findButtonByText(wrapper.element, "本体与环境")!.click();
    await flushUi(4);
    const bodyRow = wrapper.find("article.body-version-row");
    expect(bodyRow.text()).toContain("未上传");
    findButtonByText(bodyRow.element, "上传")!.click();
    await flushUi(8);
    expect(tauriMock.invocationsOf("upload_game_body_package")[0].args).toEqual({
      gameUid: game.gameUid,
      versionId: "body-zip-1",
    });
    bodyRow.find('button[aria-label="删除本地本体包"]').element.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    await flushUi(8);
    expect(tauriMock.invocationsOf("delete_game_body_package")[0].args).toEqual({
      gameUid: game.gameUid,
      versionId: "body-zip-1",
    });

    // 5. Cloud drawer (Teleport to body): restore & delete cloud version
    findButtonByText(wrapper.element, "存档与云同步")!.click();
    await flushUi(4);
    findButtonByText(wrapper.element, "云端存档")!.click();
    await flushUi(6);
    const drawer = document.body.querySelector("section.cloud-save-dialog");
    expect(drawer).not.toBeNull();
    expect(drawer!.textContent).toContain("LAPTOP-A");

    // Cloud delete uses frontend confirm guard: cancel -> 0 calls, confirm -> calls delete_cloud_save_version
    const cloudDeleteBtn = drawer!.querySelector("button.danger-button") as HTMLButtonElement;
    tauriMock.setConfirmHandler(() => false);
    cloudDeleteBtn.click();
    await flushUi(4);
    expect(tauriMock.invocationsOf("delete_cloud_save_version")).toHaveLength(0);

    tauriMock.setConfirmHandler(() => true);
    cloudDeleteBtn.click();
    await flushUi(12);
    expect(tauriMock.invocationsOf("delete_cloud_save_version")).toHaveLength(1);
    expect(tauriMock.invocationsOf("delete_cloud_save_version")[0].args).toEqual({
      gameUid: game.gameUid,
      versionId: "ver-cloud-9",
    });

    // Cloud restore invokes start_restore_cloud_save_task directly (backend shows target-path dialog)
    const freshDrawer = document.body.querySelector("section.cloud-save-dialog")!;
    findButtonByText(freshDrawer, "还原至本机")!.click();
    await flushUi(10);
    expect(tauriMock.invocationsOf("start_restore_cloud_save_task")).toHaveLength(1);

    wrapper.unmount();
  });

  it("ignores stale delayed detail and cloud responses after switching away from Game A to Game B", async () => {
    const gameA = makeGame({ gameUid: "uid-race-a", gameKey: "game-a", displayName: "Game A" });
    const gameB = makeGame({ gameUid: "uid-race-b", gameKey: "game-b", displayName: "Game B" });

    let resolveDetailA!: (value: ReturnType<typeof makeGameDetailView>) => void;
    let resolveCloudA!: (value: ReturnType<typeof makeCloudOverview>) => void;

    setupAppBackendMock(
      {
        games: [gameA, gameB],
        details: {
          [gameB.gameUid]: makeGameDetailView(gameB, {
            versions: [
              makeSaveVersionSummary({ versionId: "b-ver-1", fileCount: 7, totalBytes: 8192 }),
            ],
          }),
        },
        cloudOverviews: {
          [gameB.gameUid]: makeCloudOverview({
            status: {
              autoSyncSave: true,
              localVersionCount: 1,
              cloudVersionCount: 2,
              latestLocalCreatedAt: "1700000100",
              latestCloudCreatedAt: "1700000200",
              latestCloudVersionId: "b-cloud-2",
              syncState: "synced",
              warnings: [],
            },
            versions: [
              makeCloudVersion({ versionId: "b-cloud-1" }),
              makeCloudVersion({ versionId: "b-cloud-2" }),
            ],
          }),
        },
      },
      {
        get_game_detail_view: (args) => {
          const uid = String(args?.gameUid ?? "");
          if (uid === gameA.gameUid) {
            return new Promise((resolve) => {
              resolveDetailA = resolve;
            });
          }
          return makeGameDetailView(gameB, {
            versions: [
              makeSaveVersionSummary({ versionId: "b-ver-1", fileCount: 7, totalBytes: 8192 }),
            ],
          });
        },
        get_cloud_save_overview: (args) => {
          const uid = String(args?.gameUid ?? "");
          if (uid === gameA.gameUid) {
            return new Promise((resolve) => {
              resolveCloudA = resolve;
            });
          }
          return makeCloudOverview({
            status: {
              autoSyncSave: true,
              localVersionCount: 1,
              cloudVersionCount: 2,
              latestLocalCreatedAt: "1700000100",
              latestCloudCreatedAt: "1700000200",
              latestCloudVersionId: "b-cloud-2",
              syncState: "synced",
              warnings: [],
            },
            versions: [
              makeCloudVersion({ versionId: "b-cloud-1" }),
              makeCloudVersion({ versionId: "b-cloud-2" }),
            ],
          });
        },
      },
    );

    // Mount Game A (requests hang), then switch away (unmount A, mount B with :key pattern)
    const wrapperA = mount(GameDetailPage, {
      props: { game: gameA },
      attachTo: document.body,
    });
    await flushUi(3);
    wrapperA.unmount();

    const wrapperB = mount(GameDetailPage, {
      props: { game: gameB },
      attachTo: document.body,
    });
    await flushUi(8);
    expect(wrapperB.find("h1").text()).toContain("Game B");
    expect(wrapperB.text()).toContain("7 个文件");
    expect(wrapperB.text()).toContain("云端存档 (2)");

    // Now resolve Game A's stale delayed promises -> MUST NOT pollute Game B or crash
    resolveDetailA(
      makeGameDetailView(gameA, {
        versions: [
          makeSaveVersionSummary({ versionId: "a-stale-ver", fileCount: 99, totalBytes: 9999 }),
        ],
      }),
    );
    resolveCloudA(
      makeCloudOverview({
        status: {
          autoSyncSave: true,
          localVersionCount: 9,
          cloudVersionCount: 9,
          syncState: "conflict",
          warnings: ["stale warning"],
        },
        versions: [],
      }),
    );
    await flushUi(8);

    expect(wrapperB.find("h1").text()).toContain("Game B");
    expect(wrapperB.text()).toContain("7 个文件");
    expect(wrapperB.text()).not.toContain("99 个文件");
    expect(wrapperB.text()).toContain("云端存档 (2)");

    wrapperB.unmount();
  });

  it("opens gear manage popover without hero overflow clipping", async () => {
    const game = makeGame({ gameUid: "uid-gear", displayName: "JOJO群星之战" });
    setupAppBackendMock({
      games: [game],
      details: { [game.gameUid]: makeGameDetailView(game) },
    });

    const wrapper = mount(GameDetailPage, {
      props: { game },
    });
    await flushUi(6);

    const gearBtn = wrapper.find('button[aria-label="管理游戏"]');
    expect(gearBtn.exists()).toBe(true);
    expect(wrapper.find(".manage-menu-popover").exists()).toBe(false);

    await gearBtn.trigger("click");
    await flushUi(2);

    const popover = wrapper.find(".manage-menu-popover");
    expect(popover.exists()).toBe(true);
    expect(wrapper.find(".steam-hero > .steam-hero-bg").exists()).toBe(true);
    expect(popover.text()).toContain("更新游戏本体");
    expect(popover.text()).toContain("卸载游戏本体");
    expect(popover.text()).toContain("彻底删除游戏");

    await wrapper.find(".menu-backdrop").trigger("click");
    await flushUi(2);
    expect(wrapper.find(".manage-menu-popover").exists()).toBe(false);

    wrapper.unmount();
  });

  it("shows dirty uncommitted save banner and triggers one-click backup_save_now", async () => {
    const game = makeGame({ gameUid: "uid-dirty-disk", displayName: "深空店铺" });
    const backend = setupAppBackendMock(
      {
        games: [game],
        details: { [game.gameUid]: makeGameDetailView(game) },
        cloudOverviews: {
          [game.gameUid]: makeCloudOverview({
            status: {
              autoSyncSave: true,
              localVersionCount: 1,
              cloudVersionCount: 1,
              latestLocalCreatedAt: "1700000100",
              latestCloudCreatedAt: "1700000100",
              latestCloudVersionId: "ver-1",
              syncState: "synced",
              warnings: ["本地存档目录存在尚未备份的新改动，建议先备份后再同步"],
              localUncommittedChanges: true,
            },
          }),
        },
      },
      {
        backup_save_now: () => {
          backend.cloudOverviews[game.gameUid] = makeCloudOverview({
            status: {
              autoSyncSave: true,
              localVersionCount: 2,
              cloudVersionCount: 1,
              latestLocalCreatedAt: "1700000200",
              latestCloudCreatedAt: "1700000100",
              latestCloudVersionId: "ver-1",
              syncState: "local_ahead",
              warnings: [],
              localUncommittedChanges: false,
            },
          });
          return "ver-new-manual";
        },
      },
    );

    const wrapper = mount(GameDetailPage, {
      props: { game },
    });
    await flushUi(8);

    expect(wrapper.text()).toContain("本地磁盘有未备份改动");
    const dirtyBanner = wrapper.find(".dirty-save-banner");
    expect(dirtyBanner.exists()).toBe(true);
    const backupBtn = dirtyBanner.find("button");
    expect(backupBtn.text()).toContain("立即备份");

    await backupBtn.trigger("click");
    await flushUi(8);

    expect(tauriMock.invocationsOf("backup_save_now")).toHaveLength(1);
    expect(wrapper.find(".dirty-save-banner").exists()).toBe(false);
    expect(wrapper.text()).toContain("本地有待同步新存档");

    wrapper.unmount();
  });
});
