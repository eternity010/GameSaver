import { mount } from "@vue/test-utils";
import { describe, expect, it } from "vitest";
import LibraryStoragePage from "./LibraryStoragePage.vue";
import {
  flushUi,
  makeGame,
  makeTask,
  setupAppBackendMock,
} from "../test/fixtures";
import { tauriMock } from "../test/tauriMock";
import type { LibraryStorageOverview } from "../api";

function findButtonByText(root: ParentNode, text: string): HTMLButtonElement | undefined {
  return Array.from(root.querySelectorAll("button")).find((btn) =>
    btn.textContent?.includes(text),
  ) as HTMLButtonElement | undefined;
}

function makeStorageOverview(
  overrides: Partial<LibraryStorageOverview> = {},
): LibraryStorageOverview {
  return {
    libraryRoot: "E:\\GameSaver",
    totalBytes: 3_500_000_000,
    freeBytes: 80_000_000_000,
    sharedSaveBytes: 10_000_000,
    otherBytes: 5_000_000,
    games: [
      {
        gameUid: "uid-a",
        displayName: "Alpha Souls",
        gameBytes: 2_000_000_000,
        packageBytes: 500_000_000,
        saveBytes: 20_000_000,
      },
      {
        gameUid: "uid-b",
        displayName: "Beta Tactics",
        gameBytes: 900_000_000,
        packageBytes: 0,
        saveBytes: 15_000_000,
      },
      {
        gameUid: "uid-c",
        displayName: "Zeta Runner",
        gameBytes: 100_000_000,
        packageBytes: 250_000_000,
        saveBytes: 5_000_000,
      },
    ],
    ...overrides,
  };
}

describe("LibraryStoragePage component robustness", () => {
  it("loads storage overview, filters/sorts games, opens folders, and emits navigation events", async () => {
    const games = [
      makeGame({ gameUid: "uid-a", displayName: "Alpha Souls", managedPath: "E:\\GameSaver\\games\\uid-a" }),
      makeGame({ gameUid: "uid-b", displayName: "Beta Tactics", managedPath: "E:\\GameSaver\\games\\uid-b" }),
      makeGame({ gameUid: "uid-c", displayName: "Zeta Runner", managedPath: "E:\\GameSaver\\games\\uid-c" }),
    ];

    setupAppBackendMock(
      { games },
      {
        get_library_storage_overview: () => makeStorageOverview(),
        open_path_in_explorer: () => null,
      },
    );

    const wrapper = mount(LibraryStoragePage, {
      props: { games },
    });
    await flushUi(8);

    // Default sort = total descending -> Alpha (2.52G), Beta (915M), Zeta (355M)
    const initialNames = wrapper.findAll(".storage-row-main > strong").map((el) => el.text());
    expect(initialNames).toEqual(["Alpha Souls", "Beta Tactics", "Zeta Runner"]);
    expect(wrapper.text()).toContain("分布于 2 款游戏");

    // Filter chip: only with local ZIP -> hides Beta Tactics
    findButtonByText(wrapper.element, "仅看含本地 ZIP")!.click();
    await flushUi(2);
    expect(wrapper.findAll(".storage-row-main > strong").map((el) => el.text())).toEqual([
      "Alpha Souls",
      "Zeta Runner",
    ]);

    // Search filter narrows to Zeta
    await wrapper.find('input[aria-label="筛选存储中的游戏"]').setValue("zeta");
    await flushUi(2);
    expect(wrapper.findAll(".storage-row-main > strong").map((el) => el.text())).toEqual([
      "Zeta Runner",
    ]);

    // Clear filters & sort by name
    await wrapper.find('input[aria-label="筛选存储中的游戏"]').setValue("");
    findButtonByText(wrapper.element, "仅看含本地 ZIP")!.click();
    await wrapper.find('select[aria-label="存储排序方式"]').setValue("name");
    await flushUi(2);
    expect(wrapper.findAll(".storage-row-main > strong").map((el) => el.text())).toEqual([
      "Alpha Souls",
      "Beta Tactics",
      "Zeta Runner",
    ]);

    // Open root folder, open game detail, and go back
    findButtonByText(wrapper.element, "打开根目录")!.click();
    await flushUi(2);
    expect(tauriMock.invocationsOf("open_path_in_explorer")[0].args).toEqual({
      path: "E:\\GameSaver",
    });

    await wrapper.findAll("button.storage-row-btn")[1].trigger("click");
    expect(wrapper.emitted("openGame")?.[0]).toEqual(["uid-b"]);

    findButtonByText(wrapper.element, "返回")!.click();
    expect(wrapper.emitted("back")).toHaveLength(1);

    wrapper.unmount();
  });

  it("blocks ZIP cleanup on running games, respects confirm cancellation, and deletes all local ZIPs on confirmation", async () => {
    const games = [
      makeGame({ gameUid: "uid-a", displayName: "Alpha Souls" }),
      makeGame({ gameUid: "uid-c", displayName: "Zeta Runner" }),
    ];

    let overview = makeStorageOverview();
    const backend = setupAppBackendMock(
      { games },
      {
        get_library_storage_overview: () => ({
          ...overview,
          games: overview.games.map((g) => ({ ...g })),
        }),
        list_game_body_versions: (args) => {
          const uid = String(args?.gameUid ?? "");
          if (uid === "uid-a") {
            return [
              {
                versionId: "zip-1",
                gameUid: uid,
                createdAt: "1700000100",
                archivePath: "",
                fileCount: 10,
                totalBytes: 500_000_000,
                packagePath: "E:\\GameSaver\\body-packages\\uid-a\\zip-1.zip",
                packageSize: 250_000_000,
                excludedItems: [],
              },
              {
                versionId: "zip-2",
                gameUid: uid,
                createdAt: "1700000200",
                archivePath: "",
                fileCount: 10,
                totalBytes: 500_000_000,
                packagePath: "E:\\GameSaver\\body-packages\\uid-a\\zip-2.zip",
                packageSize: 250_000_000,
                excludedItems: [],
              },
            ];
          }
          return [];
        },
        delete_game_body_package: (args) => {
          const versionId = String(args?.versionId ?? "");
          const taskId = `task-del-${versionId}`;
          backend.taskDetails[taskId] = makeTask({
            taskId,
            taskType: "delete_game_body_package",
            status: "success",
            progress: 100,
            message: "已删除",
            gameUid: String(args?.gameUid ?? ""),
          });
          overview = makeStorageOverview({
            games: overview.games.map((g) =>
              g.gameUid === "uid-a" ? { ...g, packageBytes: 0 } : g,
            ),
          });
          return taskId;
        },
      },
    );

    const wrapper = mount(LibraryStoragePage, {
      props: {
        games,
        runningGameUids: new Set(["uid-c"]),
      },
    });
    await flushUi(8);

    const rowItems = wrapper.findAll("li.storage-row-item");
    // Zeta Runner (row 2) is running -> its "清 ZIP" button MUST be disabled
    const zetaCleanBtn = findButtonByText(rowItems[2].element, "清 ZIP")!;
    expect(zetaCleanBtn.disabled).toBe(true);
    expect(zetaCleanBtn.title).toContain("游戏运行中");

    // Alpha Souls (row 0) is idle -> cancel confirm makes ZERO delete_game_body_package calls
    const alphaCleanBtn = findButtonByText(rowItems[0].element, "清 ZIP")!;
    expect(alphaCleanBtn.disabled).toBe(false);

    tauriMock.setConfirmHandler(() => false);
    alphaCleanBtn.click();
    await flushUi(8);
    expect(tauriMock.invocationsOf("list_game_body_versions")).toHaveLength(1);
    expect(tauriMock.invocationsOf("delete_game_body_package")).toHaveLength(0);

    // Confirm -> deletes BOTH local ZIP versions, emits refreshLibrary, and refreshes overview
    tauriMock.setConfirmHandler(() => true);
    alphaCleanBtn.click();
    await flushUi(14);

    const deleteCalls = tauriMock.invocationsOf("delete_game_body_package");
    expect(deleteCalls).toHaveLength(2);
    expect(deleteCalls.map((c) => c.args?.versionId)).toEqual(["zip-1", "zip-2"]);
    expect(wrapper.emitted("refreshLibrary")).toHaveLength(1);
    expect(wrapper.find(".storage-action-feedback").text()).toContain("已清理「Alpha Souls」的 2 个本地 ZIP 缓存");

    wrapper.unmount();
  });

  it("preserves previously loaded overview when refresh fails and surfaces ZIP cleanup failures cleanly", async () => {
    const games = [makeGame({ gameUid: "uid-a", displayName: "Alpha Souls" })];
    let shouldFailOverview = false;

    const backend = setupAppBackendMock(
      { games },
      {
        get_library_storage_overview: () => {
          if (shouldFailOverview) {
            throw new Error("磁盘短暂不可用");
          }
          return makeStorageOverview();
        },
        list_game_body_versions: () => [
          {
            versionId: "zip-locked",
            gameUid: "uid-a",
            createdAt: "1700000100",
            archivePath: "",
            fileCount: 10,
            totalBytes: 500_000_000,
            packagePath: "E:\\GameSaver\\body-packages\\uid-a\\zip-locked.zip",
            packageSize: 250_000_000,
            excludedItems: [],
          },
        ],
        delete_game_body_package: () => {
          backend.taskDetails["task-del-fail"] = makeTask({
            taskId: "task-del-fail",
            taskType: "delete_game_body_package",
            status: "failed",
            progress: 100,
            message: "删除失败",
            error: "ZIP 文件正被其他进程占用",
            gameUid: "uid-a",
          });
          return "task-del-fail";
        },
      },
    );

    const wrapper = mount(LibraryStoragePage, {
      props: { games },
    });
    await flushUi(8);
    expect(wrapper.text()).toContain("Alpha Souls");

    // 1. Failed ZIP cleanup shows error and resets cleaningUid so button is usable again
    tauriMock.setConfirmHandler(() => true);
    const cleanBtn = findButtonByText(wrapper.element, "清 ZIP")!;
    cleanBtn.click();
    await flushUi(12);
    expect(wrapper.find(".storage-action-feedback.error-message").text()).toContain(
      "ZIP 文件正被其他进程占用",
    );
    expect(cleanBtn.disabled).toBe(false);

    // 2. Refresh error preserves existing overview data and shows fallback banner
    shouldFailOverview = true;
    findButtonByText(wrapper.element, "刷新统计")!.click();
    await flushUi(8);
    expect(wrapper.find(".error-message").text()).toContain("刷新失败，下方仍显示上次结果");
    expect(wrapper.text()).toContain("Alpha Souls");

    wrapper.unmount();
  });
});
