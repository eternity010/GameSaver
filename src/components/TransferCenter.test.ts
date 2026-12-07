import { mount, flushPromises } from "@vue/test-utils";
import { describe, expect, it, vi } from "vitest";
import TransferCenter from "./TransferCenter.vue";
import type { AppTask } from "../api";
import type { Game } from "../domain/game";
import { tauriMock } from "../test/tauriMock";

function makeGame(uid: string, name: string): Game {
  return {
    gameUid: uid,
    gameKey: uid,
    displayName: name,
    managedPath: `E:\\Games\\${uid}`,
    lifecycle: "active",
    health: "ready",
    cloudStatus: "local_only",
    launch: { executableRelativePath: "Game.exe", arguments: [] },
  };
}

describe("TransferCenter component integration", () => {
  it("renders active upload speed, reacts to task-changed events, and emits openGame when clicking game link", async () => {
    let tasks: AppTask[] = [
      {
        taskId: "up-1",
        taskType: "upload_game_body_package",
        category: "body_transfer",
        gameUid: "game-a",
        status: "running",
        progress: 64,
        message: "正在上传本体包分片 128/200 · 7.25 MB/s",
        createdAt: "1796555000000",
      },
    ];
    tauriMock.onInvoke("list_tasks", () => tasks);

    const wrapper = mount(TransferCenter, {
      props: {
        games: [makeGame("game-a", "JOJO群星之战")],
        cloudGames: [],
      },
    });
    await flushPromises();

    expect(wrapper.text()).toContain("上传游戏本体");
    expect(wrapper.text()).toContain("正在上传本体包分片 128/200 · 7.25 MB/s");
    expect(wrapper.text()).toContain("64%");

    await wrapper.find(".transfer-game-link").trigger("click");
    expect(wrapper.emitted("openGame")).toEqual([["game-a"]]);

    // 后端推送进度变化，真实 DOM 同步更新为备用节点与完成状态
    vi.useFakeTimers();
    try {
      tasks = [
        {
          ...tasks[0],
          status: "success",
          progress: 100,
          message: "游戏本体包上传完成",
        },
      ];
      tauriMock.emit("task-changed", { taskId: "up-1", kind: "finished", gameUid: "game-a" });
      await vi.advanceTimersByTimeAsync(100);
      await flushPromises();
    } finally {
      vi.useRealTimers();
    }

    expect(wrapper.text()).toContain("游戏本体包上传完成");
    expect(wrapper.text()).toContain("历史记录");
    wrapper.unmount();
  });

  it("handles cancel confirmation, attention metric filter for interrupted tasks, and batch retry deduplication", async () => {
    let tasks: AppTask[] = [
      {
        taskId: "run-1",
        taskType: "sync_cloud_save",
        category: "cloud_save_sync",
        gameUid: "game-a",
        status: "running",
        progress: 40,
        message: "正在上传存档包分片 1/2 · 2.50 MB/s",
        createdAt: "3000",
      },
      {
        taskId: "int-old",
        taskType: "sync_cloud_save",
        category: "cloud_save_sync",
        gameUid: "game-a",
        status: "interrupted",
        progress: 10,
        message: "异常中断",
        createdAt: "1000",
        retry: { operation: "sync_cloud_save", gameUid: "game-a", versionId: "v1" },
      },
      {
        taskId: "int-new",
        taskType: "sync_cloud_save",
        category: "cloud_save_sync",
        gameUid: "game-a",
        status: "interrupted",
        progress: 25,
        message: "异常中断",
        createdAt: "2000",
        retry: { operation: "sync_cloud_save", gameUid: "game-a", versionId: "v2" },
      },
      {
        taskId: "int-b",
        taskType: "sync_cloud_save",
        category: "cloud_save_sync",
        gameUid: "game-b",
        status: "interrupted",
        progress: 15,
        message: "异常中断",
        createdAt: "1500",
        retry: { operation: "sync_cloud_save", gameUid: "game-b", versionId: "vb1" },
      },
    ];
    tauriMock
      .mockCommands({
        list_tasks: () => tasks,
        cancel_task: () => undefined,
        start_upload_save_version_task: (args) => `retry-${String(args?.gameUid)}-${String(args?.versionId)}`,
        delete_tasks: (args) => {
          const ids = (args?.taskIds as string[]) ?? [];
          tasks = tasks.filter((item) => !ids.includes(item.taskId));
          return ids.length;
        },
      })
      .setConfirmResult(false);

    const wrapper = mount(TransferCenter, {
      props: {
        games: [makeGame("game-a", "游戏甲"), makeGame("game-b", "游戏乙")],
        cloudGames: [],
      },
    });
    await flushPromises();

    // 取消确认返回 false 时不得发 cancel_task
    const cancelButton = wrapper.findAll(".transfer-card-actions button").find((btn) => btn.text().trim() === "取消");
    expect(cancelButton).toBeTruthy();
    await cancelButton!.trigger("click");
    await flushPromises();
    expect(tauriMock.invocationsOf("cancel_task")).toHaveLength(0);

    // 确认取消后发出 cancel_task
    tauriMock.setConfirmResult(true);
    await cancelButton!.trigger("click");
    await flushPromises();
    expect(tauriMock.invocationsOf("cancel_task")).toEqual([
      { command: "cancel_task", args: { taskId: "run-1" } },
    ]);

    // 点击顶部「需关注」指标（当前仅有 interrupted、无 failed），应切到异常中断并展示 3 条记录而非空列表
    const attentionMetric = wrapper.findAll(".downloads-metric")[1];
    await attentionMetric.trigger("click");
    await flushPromises();
    expect(wrapper.findAll(".download-card")).toHaveLength(3);

    // 点击「重试全部失败」：同游戏甲只提交最新 v2，跳过旧 v1，并提交游戏乙 vb1
    const retryAllBtn = wrapper.find(".downloads-retry-all-btn");
    await retryAllBtn.trigger("click");
    await flushPromises();

    expect(tauriMock.invocationsOf("start_upload_save_version_task")).toEqual([
      { command: "start_upload_save_version_task", args: { gameUid: "game-a", versionId: "v2" } },
      { command: "start_upload_save_version_task", args: { gameUid: "game-b", versionId: "vb1" } },
    ]);
    expect(wrapper.text()).toContain("已跳过 1 条同游戏旧同步记录");
    wrapper.unmount();
  });
});
