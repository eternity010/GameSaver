import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { AppTask } from "./api";
import {
  taskCancelHint,
  taskCategoryOf,
  taskPolicyOf,
  useTaskFeed,
  waitForTaskCompletion,
} from "./taskFeed";
import { tauriMock } from "./test/tauriMock";

function makeTask(overrides: Partial<AppTask> = {}): AppTask {
  return {
    taskId: "t1",
    taskType: "sync_cloud_save",
    category: "cloud_save_sync",
    status: "running",
    progress: 20,
    message: "正在上传存档包",
    gameUid: "game-1",
    createdAt: "1000",
    ...overrides,
  };
}

async function flushMicrotasks(): Promise<void> {
  await Promise.resolve();
  await Promise.resolve();
}

describe("taskFeed", () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it("resolves category policies, cancellable overrides, and custom cancel hints", () => {
    expect(taskCategoryOf(makeTask({ category: undefined }))).toBe("maintenance");
    expect(taskPolicyOf(makeTask({ category: "save_restore" })).cancellable).toBe(false);
    expect(taskPolicyOf(makeTask({ category: "cloud_save_sync", cancellable: false })).cancellable).toBe(false);
    expect(taskCancelHint(makeTask({ taskType: "upload_game_body_package", category: "body_transfer" }))).toContain("临时分片");
    expect(taskCancelHint(makeTask({ taskType: "launch_game", category: "session" }))).toContain("不会保存");
  });

  it("shares a single listener across subscribers, debounces task-changed bursts, and cleans up on release", async () => {
    let listCalls = 0;
    let currentTasks: AppTask[] = [makeTask({ taskId: "t1", status: "running", progress: 15 })];
    tauriMock.onInvoke("list_tasks", () => {
      listCalls++;
      return currentTasks;
    });

    const subA = useTaskFeed();
    const subB = useTaskFeed();
    await flushMicrotasks();

    expect(listCalls).toBe(1);
    expect(tauriMock.listenerCount("task-changed")).toBe(1);
    expect(subA.tasks.value[0]?.progress).toBe(15);
    expect(subB.tasks.value).toBe(subA.tasks.value);

    // 连续 3 次事件在 80ms 防抖窗口内合并成 1 次 list_tasks
    currentTasks = [makeTask({ taskId: "t1", status: "success", progress: 100 })];
    tauriMock.emit("task-changed", { taskId: "t1", kind: "updated" });
    tauriMock.emit("task-changed", { taskId: "t1", kind: "updated" });
    tauriMock.emit("task-changed", { taskId: "t1", kind: "finished" });
    expect(listCalls).toBe(1);

    await vi.advanceTimersByTimeAsync(80);
    expect(listCalls).toBe(2);
    expect(subA.tasks.value[0]?.status).toBe("success");

    // 全部释放后不再保留底层监听器
    subA.release();
    expect(tauriMock.listenerCount("task-changed")).toBe(1);
    subB.release();
    expect(tauriMock.listenerCount("task-changed")).toBe(0);
  });

  it("waitForTaskCompletion wakes immediately on matching task-changed and ignores unrelated tasks", async () => {
    let taskState: AppTask = makeTask({ taskId: "target", status: "running", progress: 40 });
    let getCalls = 0;
    tauriMock.onInvoke("get_task", (args) => {
      getCalls++;
      expect(args?.taskId).toBe("target");
      return taskState;
    });

    const pending = waitForTaskCompletion("target", { timeoutMs: 10_000, fallbackMs: 5000 });
    await flushMicrotasks();
    expect(getCalls).toBe(1);

    // 不相干任务的事件不应触发提前查询
    tauriMock.emit("task-changed", { taskId: "other-task", kind: "finished" });
    await vi.advanceTimersByTimeAsync(50);
    expect(getCalls).toBe(1);

    // 匹配任务事件在 40ms 防抖后立即唤醒并解析终态
    taskState = makeTask({ taskId: "target", status: "success", progress: 100, message: "同步完成" });
    tauriMock.emit("task-changed", { taskId: "target", kind: "finished" });
    await vi.advanceTimersByTimeAsync(40);

    const finished = await pending;
    expect(finished.status).toBe("success");
    expect(finished.message).toBe("同步完成");
    expect(tauriMock.listenerCount("task-changed")).toBe(0);
  });

  it("waitForTaskCompletion rejects cleanly on timeout or task not found", async () => {
    tauriMock.onInvoke("get_task", () => {
      throw new Error("task not found");
    });
    await expect(waitForTaskCompletion("missing-id")).rejects.toThrow("task not found");

    tauriMock.onInvoke("get_task", () => makeTask({ taskId: "stuck", status: "running" }));
    const timedOut = waitForTaskCompletion("stuck", { timeoutMs: 500, fallbackMs: 2000 });
    const assertion = expect(timedOut).rejects.toThrow("等待任务完成超时");
    await vi.advanceTimersByTimeAsync(500);
    await assertion;
  });
});
