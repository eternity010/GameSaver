import { flushPromises, mount } from "@vue/test-utils";
import { createPinia, setActivePinia } from "pinia";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { APP_EVENTS } from "../../api/events";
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
import { useNotificationsStore } from "../../stores/notifications";
import { useSyncStore } from "../../stores/sync";
import { useToastStore } from "../../stores/toast";
import { useVaultStore } from "../../stores/vault";

describe("NotificationCenter, Live Transfer Progress & Registry Diff Banner", () => {
  beforeEach(() => {
    mockCtrl.reset();
    document.body.innerHTML = "";
    setActivePinia(createPinia());
  });

  afterEach(() => {
    document.body.innerHTML = "";
  });

  it("streams body upload progress into GameEnvTab, BodyArchivePage and TopBar NotificationCenter", async () => {
    const pinia = createPinia();
    const wrapper = mount(App, {
      attachTo: document.body,
      global: { plugins: [pinia] },
    });
    await flushPromises();

    const library = useLibraryStore(pinia);
    library.selectGame("hollow_knight");
    await flushPromises();

    // 切换到「启动与环境」Tab
    const envTabBtn = wrapper
      .findAll("button")
      .find((b) => b.text().includes("启动与环境"));
    expect(envTabBtn).toBeDefined();
    envTabBtn!.element.dispatchEvent(new MouseEvent("mousedown", { bubbles: true, button: 0 }));
    await envTabBtn!.trigger("click");
    await flushPromises();

    // 推送后端实时上传进度事件
    mockCtrl.emit(APP_EVENTS.SYNC_TRANSFER_PROGRESS, {
      transferId: "tx-body-1",
      gameId: "hollow_knight",
      gameName: "Hollow Knight",
      direction: "push",
      kind: "body_upload",
      stage: "正在上传到云端（分片传输中）...",
      doneBytes: 26 * 1024 * 1024,
      totalBytes: 40 * 1024 * 1024,
      speedBytesPerSec: 10 * 1024 * 1024,
      doneFiles: 120,
      totalFiles: 120,
      percent: 65,
      status: "running",
    });
    await flushPromises();

    // 1. GameEnvTab 内联进度条实时展示进度、字节数、实时网速与预计剩余时间
    const inlineBar = wrapper.find('[data-testid="body-upload-progress"]');
    expect(inlineBar.exists()).toBe(true);
    expect(inlineBar.text()).toContain("总进度 65%");
    expect(inlineBar.text()).toContain("正在上传到云端");
    expect(inlineBar.text()).toContain("26.0 MB / 40.0 MB");
    expect(inlineBar.find('[data-testid="task-speed-label"]').text()).toContain("10.0 MB/s");
    expect(inlineBar.find('[data-testid="task-eta-label"]').text()).toContain("剩余约");

    // 2. TopBar 通知中心按钮切换为实时进度胶囊
    const topBtn = wrapper.find('[data-testid="notification-center-btn"]');
    expect(topBtn.exists()).toBe(true);
    expect(topBtn.text()).toContain("上传中 65%");

    // 3. 切到本体云库页面，进度条依然持续可见
    library.setView("body_ext");
    await flushPromises();
    const storeBar = wrapper.find('[data-testid="store-upload-progress"]');
    expect(storeBar.exists()).toBe(true);
    expect(storeBar.text()).toContain("65%");

    // 4. 完成事件到达后，TopBar 恢复常态，通知中心面板保留已完成记录
    mockCtrl.emit(APP_EVENTS.SYNC_TRANSFER_PROGRESS, {
      transferId: "tx-body-1",
      gameId: "hollow_knight",
      gameName: "Hollow Knight",
      direction: "push",
      kind: "body_upload",
      stage: "纯净本体上传完成（120 个文件）",
      doneBytes: 40 * 1024 * 1024,
      totalBytes: 40 * 1024 * 1024,
      doneFiles: 120,
      totalFiles: 120,
      percent: 100,
      status: "done",
    });
    await flushPromises();

    expect(wrapper.find('[data-testid="store-upload-progress"]').exists()).toBe(false);
    expect(topBtn.text()).not.toContain("上传中");

    await topBtn.trigger("click");
    await flushPromises();
    const panel = wrapper.find('[data-testid="notification-center-panel"]');
    expect(panel.exists()).toBe(true);
    expect(panel.text()).toContain("Hollow Knight");
    expect(panel.text()).toContain("100%");
    expect(panel.text()).toContain("纯净本体上传完成");

    // 清理已完成任务
    await wrapper.find('[data-testid="notif-clear-tasks"]').trigger("click");
    await flushPromises();
    expect(panel.text()).toContain("当前没有传输或暂存任务");
    wrapper.unmount();
  });

  it("archives toasts in NotificationCenter history with unread badge, mark-all-read and clear", async () => {
    const pinia = createPinia();
    const wrapper = mount(App, {
      attachTo: document.body,
      global: { plugins: [pinia] },
    });
    await flushPromises();

    const toast = useToastStore(pinia);
    toast.push("已截取游戏窗口画面", "info", 0);
    toast.push("纯净本体已上传至云端商店", "success", 0);
    await flushPromises();

    const badge = wrapper.find('[data-testid="notification-unread-badge"]');
    expect(badge.exists()).toBe(true);
    expect(badge.text().trim()).toBe("2");

    await wrapper.find('[data-testid="notification-center-btn"]').trigger("click");
    await flushPromises();

    const historyList = wrapper.find('[data-testid="notif-history-list"]');
    expect(historyList.text()).toContain("已截取游戏窗口画面");
    expect(historyList.text()).toContain("纯净本体已上传至云端商店");

    await wrapper.find('[data-testid="notif-mark-all-read"]').trigger("click");
    await flushPromises();
    expect(wrapper.find('[data-testid="notification-unread-badge"]').exists()).toBe(false);

    await wrapper.find('[data-testid="notif-clear-history"]').trigger("click");
    await flushPromises();
    expect(historyList.text()).toContain("暂无通知记录");
    wrapper.unmount();
  });

  it("shows changed registry count in WorkbenchBannerSlot when only registry keys changed", async () => {
    mockCtrl.handlers.vault_get_workbench = () => {
      const wb = makeSampleWorkbench("hollow_knight");
      wb.workspaceDiff = {
        game_id: "hollow_knight",
        has_changes: true,
        head_snapshot_id: "snap-hk-002",
        diff: {
          added_files: [],
          modified_files: [],
          removed_files: [],
          changed_registries: ["HKCU\\Software\\HT3Studio\\DreamOfLadyZombie"],
        },
      };
      return wb;
    };

    const pinia = createPinia();
    const wrapper = mount(App, {
      attachTo: document.body,
      global: { plugins: [pinia] },
    });
    await flushPromises();

    useLibraryStore(pinia).selectGame("hollow_knight");
    await flushPromises();

    expect(useVaultStore(pinia).workspaceDiff?.has_changes).toBe(true);
    const banner = wrapper.find('[data-testid="banner-workspace-diff"]');
    expect(banner.exists()).toBe(true);
    expect(banner.text()).toContain("注册表 1");
    wrapper.unmount();
  });

  it("hydrates interrupted staged transfers on startup and supports retry, cancel and staging discard", async () => {
    mockCtrl.handlers.body_ext_list_transfers = () => [
      {
        transferId: "tx-recovered-1",
        gameId: "hollow_knight",
        gameName: "Hollow Knight",
        remoteId: "remote-1",
        kind: "body_upload",
        direction: "push",
        status: "interrupted",
        phase: "uploading",
        stage: "上次传输已中断（本地暂存归档完整，可跳过前置阶段直接续传）",
        percent: 65,
        doneBytes: 26 * 1024 * 1024,
        totalBytes: 40 * 1024 * 1024,
        speedBytesPerSec: 0,
        doneFiles: 120,
        totalFiles: 120,
        versionId: "v-rec-1",
        archiveReady: true,
        stagingBytes: 40 * 1024 * 1024,
        uploadedParts: 6,
        totalParts: 10,
        errorMessage: null,
        canCancel: false,
        canRetry: true,
        canDiscard: true,
        createdAt: 1735005000,
        updatedAt: 1735005100,
      },
    ];

    const pinia = createPinia();
    const wrapper = mount(App, {
      attachTo: document.body,
      global: { plugins: [pinia] },
    });
    await flushPromises();

    // 1. 启动自动恢复中断任务并在 TopBar 显示「待续传 (1)」
    const topBtn = wrapper.find('[data-testid="notification-center-btn"]');
    expect(topBtn.text()).toContain("待续传 (1)");

    // 2. 打开通知中心，检查阶段步进条、分片进度与暂存体积
    await topBtn.trigger("click");
    await flushPromises();
    const card = wrapper.find('[data-testid="notif-task-tx-recovered-1"]');
    expect(card.exists()).toBe(true);
    expect(card.text()).toContain("打包 ✓");
    expect(card.text()).toContain("校验 ✓");
    expect(card.text()).toContain("分片 6/10");
    expect(card.text()).toContain("暂存 40.0 MB · 可续传");
    expect(card.find('[data-testid="task-retry-btn"]').text()).toContain("跳过前置直接续传");

    // 3. 点击「跳过前置直接续传」触发 body_ext_retry_transfer
    await card.find('[data-testid="task-retry-btn"]').trigger("click");
    await flushPromises();
    expect(
      mockCtrl.invocations.some(
        (i) => i.cmd === "body_ext_retry_transfer" && i.args?.transferId === "tx-recovered-1",
      ),
    ).toBe(true);
    expect(card.text()).toContain("100%");

    // 4. 推送新的进行中任务，测试「取消任务」与「清理暂存」管控闭环
    mockCtrl.emit(APP_EVENTS.SYNC_TRANSFER_PROGRESS, {
      transferId: "tx-live-cancel",
      gameId: "elden_ring",
      gameName: "Elden Ring",
      direction: "push",
      kind: "body_upload",
      phase: "uploading",
      stage: "正在分片上传纯净本体归档 (50%)",
      doneBytes: 20 * 1024 * 1024,
      totalBytes: 40 * 1024 * 1024,
      doneFiles: 50,
      totalFiles: 50,
      percent: 50,
      status: "running",
      archiveReady: true,
      stagingBytes: 40 * 1024 * 1024,
      canCancel: true,
      canRetry: false,
      canDiscard: false,
    });
    await flushPromises();

    const liveCard = wrapper.find('[data-testid="notif-task-tx-live-cancel"]');
    await liveCard.find('[data-testid="task-cancel-btn"]').trigger("click");
    await flushPromises();
    expect(
      mockCtrl.invocations.some(
        (i) => i.cmd === "body_ext_cancel_transfer" && i.args?.transferId === "tx-live-cancel",
      ),
    ).toBe(true);

    // 取消后显示「清理暂存」，点击释放空间并从列表移除
    const discardBtn = liveCard.find('[data-testid="task-discard-btn"]');
    expect(discardBtn.exists()).toBe(true);
    await discardBtn.trigger("click");
    await flushPromises();
    expect(
      mockCtrl.invocations.some(
        (i) => i.cmd === "body_ext_discard_transfer" && i.args?.transferId === "tx-live-cancel",
      ),
    ).toBe(true);
    expect(wrapper.find('[data-testid="notif-task-tx-live-cancel"]').exists()).toBe(false);

    // 5. 推送「关闭游戏自动云同步」完成事件：应自动写入通知历史与任务记录
    mockCtrl.emit(APP_EVENTS.SYNC_TRANSFER_PROGRESS, {
      transferId: "tx-auto-exit-1",
      gameId: "hollow_knight",
      gameName: "Hollow Knight",
      direction: "push",
      kind: "save_sync",
      stage: "自动云同步：已推送 3 个存档对象（1 个增量包）",
      doneBytes: 0,
      totalBytes: 0,
      percent: 100,
      status: "done",
    });
    await flushPromises();
    expect(wrapper.find('[data-testid="notif-history-list"]').text()).toContain(
      "Hollow Knight · 自动云同步：已推送 3 个存档对象",
    );
    wrapper.unmount();
  });

  it("keeps task-cancel-btn clickable while body_ext_retry_transfer is still in flight", async () => {
    let resolveRetry!: (val: unknown) => void;
    const retryPromise = new Promise((res) => {
      resolveRetry = res;
    });

    const baseTask = {
      transferId: "tx-retry-cancel",
      gameId: "hollow_knight",
      gameName: "Hollow Knight",
      remoteId: "remote-1",
      kind: "body_upload",
      direction: "push",
      status: "interrupted",
      phase: "uploading",
      stage: "上次传输已中断",
      percent: 40,
      doneBytes: 16 * 1024 * 1024,
      totalBytes: 40 * 1024 * 1024,
      speedBytesPerSec: 0,
      doneFiles: 50,
      totalFiles: 50,
      versionId: "v-1",
      archiveReady: true,
      stagingBytes: 40 * 1024 * 1024,
      uploadedParts: 4,
      totalParts: 10,
      errorMessage: null,
      canCancel: false,
      canRetry: true,
      canDiscard: true,
      createdAt: 1735005000,
      updatedAt: 1735005100,
    };
    mockCtrl.handlers.body_ext_list_transfers = () => [baseTask];
    mockCtrl.handlers["body_ext_retry_transfer"] = () => retryPromise;

    const pinia = createPinia();
    const wrapper = mount(App, {
      attachTo: document.body,
      global: { plugins: [pinia] },
    });
    await flushPromises();

    await wrapper.find('[data-testid="notification-center-btn"]').trigger("click");
    await flushPromises();

    const card = wrapper.find('[data-testid="notif-task-tx-retry-cancel"]');
    // 点击重试（此时 retryPromise 尚未结束）
    await card.find('[data-testid="task-retry-btn"]').trigger("click");
    await flushPromises();

    // 后端推送运行中进度事件：取消按钮必须可点击（绝不可被 retry 的 busy 状态锁死）
    mockCtrl.emit(APP_EVENTS.SYNC_TRANSFER_PROGRESS, {
      transferId: "tx-retry-cancel",
      gameId: "hollow_knight",
      gameName: "Hollow Knight",
      direction: "push",
      kind: "body_upload",
      phase: "uploading",
      stage: "正在分卷上传纯净本体 (55%)",
      doneBytes: 22 * 1024 * 1024,
      totalBytes: 40 * 1024 * 1024,
      doneFiles: 50,
      totalFiles: 50,
      percent: 55,
      status: "running",
      archiveReady: true,
      stagingBytes: 40 * 1024 * 1024,
      canCancel: true,
      canRetry: false,
      canDiscard: false,
    });
    await flushPromises();

    const cancelBtn = card.find('[data-testid="task-cancel-btn"]');
    expect(cancelBtn.exists()).toBe(true);
    expect((cancelBtn.element as HTMLButtonElement).disabled).toBe(false);

    await cancelBtn.trigger("click");
    await flushPromises();
    expect(
      mockCtrl.invocations.some(
        (i) => i.cmd === "body_ext_cancel_transfer" && i.args?.transferId === "tx-retry-cancel",
      ),
    ).toBe(true);

    resolveRetry({ ...baseTask, status: "cancelled", canCancel: false, canRetry: true });
    await flushPromises();
    wrapper.unmount();
  });

  it("preserves recoverable body tasks past MAX_TASKS, excludes failed save_sync from recoverable, clears stale sync feedback on SYNC_COMPLETED, and honors stillArmed", async () => {
    const completedMany = Array.from({ length: 34 }, (_, idx) => ({
      transferId: `tx-done-${idx}`,
      gameId: "hollow_knight",
      gameName: "Hollow Knight",
      remoteId: "remote-1",
      kind: "body_upload",
      direction: "push",
      status: "done",
      phase: "done",
      stage: "完成",
      percent: 100,
      doneBytes: 100,
      totalBytes: 100,
      speedBytesPerSec: 0,
      doneFiles: 1,
      totalFiles: 1,
      versionId: `v-${idx}`,
      archiveReady: false,
      stagingBytes: 0,
      uploadedParts: 1,
      totalParts: 1,
      errorMessage: null,
      canCancel: false,
      canRetry: false,
      canDiscard: true,
      createdAt: 1735006000 - idx,
      updatedAt: 1735006000 - idx,
    }));
    const oldestRecoverable = {
      ...completedMany[0],
      transferId: "tx-old-interrupted",
      status: "interrupted",
      phase: "uploading",
      stage: "中断可重试",
      percent: 30,
      stagingBytes: 0,
      canRetry: true,
      createdAt: 1735000001,
      updatedAt: 1735000001,
    };
    mockCtrl.handlers.body_ext_list_transfers = () => [...completedMany, oldestRecoverable];

    const pinia = createPinia();
    const wrapper = mount(App, {
      attachTo: document.body,
      global: { plugins: [pinia] },
    });
    await flushPromises();

    const notifications = useNotificationsStore(pinia);
    const sync = useSyncStore(pinia);
    const library = useLibraryStore(pinia);

    // 1. >30 条记录中，最旧的 interrupted 本体任务不得被 slice(0, 30) 裁掉
    expect(notifications.recoverableTasks.map((t) => t.transferId)).toContain("tx-old-interrupted");
    notifications.clearFinishedTasks();
    expect(notifications.tasks.map((t) => t.transferId)).toEqual(["tx-old-interrupted"]);

    // 2. 失败的 save_sync 不可计入「待续传」recoverableTasks
    mockCtrl.emit(APP_EVENTS.SYNC_TRANSFER_PROGRESS, {
      transferId: "tx-save-err",
      gameId: "hollow_knight",
      gameName: "Hollow Knight",
      direction: "push",
      kind: "save_sync",
      stage: "退出自动云同步失败：网络超时",
      doneBytes: 0,
      totalBytes: 0,
      status: "error",
    });
    await flushPromises();
    expect(notifications.recoverableTasks.some((t) => t.transferId === "tx-save-err")).toBe(false);

    // 3. SYNC_COMPLETED 到达时清除旧的 lastFeedback（避免残留「本地领先 1 个快照」）
    sync.setLastFeedback("hollow_knight", "本地领先云端 1 个快照", "info", "main", "snap-old");
    mockCtrl.emit(APP_EVENTS.SYNC_COMPLETED, {
      gameId: "hollow_knight",
      remoteId: "remote-1",
      tipSnapshotId: "snap-new",
    });
    await flushPromises();
    expect(sync.lastFeedbackByGame.hollow_knight).toBeUndefined();

    // 4. COVER_CAPTURE_FAILED 若 stillArmed: true 则保持快捷键待命态，false 才清掉
    await library.armCoverCapture("hollow_knight");
    const capId = library.armedCapture!.captureId;
    mockCtrl.emit(APP_EVENTS.COVER_CAPTURE_FAILED, {
      captureId: capId,
      gameId: "hollow_knight",
      message: "请先切到游戏窗口再按快捷键",
      stillArmed: true,
    });
    await flushPromises();
    expect(library.armedCapture?.captureId).toBe(capId);

    mockCtrl.emit(APP_EVENTS.COVER_CAPTURE_FAILED, {
      captureId: capId,
      gameId: "hollow_knight",
      message: "快捷键截屏已超时",
      stillArmed: false,
    });
    await flushPromises();
    expect(library.armedCapture).toBeNull();
    wrapper.unmount();
  });

  it("persists finished body task deletion on clearFinishedTasks, per-card dismiss, and clearAllClearable without touching recoverable tasks", async () => {
    mockCtrl.handlers.body_ext_list_transfers = () => [
      {
        transferId: "tx-done-upload",
        gameId: "hollow_knight",
        gameName: "Hollow Knight",
        remoteId: "remote-1",
        kind: "body_upload",
        direction: "push",
        status: "done",
        phase: "done",
        stage: "纯净本体上传完成（120 个文件）",
        percent: 100,
        doneBytes: 4096,
        totalBytes: 4096,
        speedBytesPerSec: 0,
        doneFiles: 120,
        totalFiles: 120,
        versionId: "v-1",
        archiveReady: false,
        stagingBytes: 0,
        uploadedParts: 1,
        totalParts: 1,
        errorMessage: null,
        canCancel: false,
        canRetry: false,
        canDiscard: true,
        createdAt: 1735005000,
        updatedAt: 1735005100,
      },
      {
        transferId: "tx-done-install",
        gameId: "elden_ring",
        gameName: "Elden Ring",
        remoteId: "remote-1",
        kind: "body_install",
        direction: "pull",
        status: "done",
        phase: "done",
        stage: "纯净本体安装完成（300 个文件）",
        percent: 100,
        doneBytes: 8192,
        totalBytes: 8192,
        speedBytesPerSec: 0,
        doneFiles: 300,
        totalFiles: 300,
        versionId: "v-2",
        archiveReady: false,
        stagingBytes: 0,
        uploadedParts: 0,
        totalParts: 0,
        errorMessage: null,
        canCancel: false,
        canRetry: false,
        canDiscard: true,
        createdAt: 1735005200,
        updatedAt: 1735005300,
      },
      {
        transferId: "tx-interrupted-keep",
        gameId: "hollow_knight",
        gameName: "Hollow Knight",
        remoteId: "remote-1",
        kind: "body_upload",
        direction: "push",
        status: "interrupted",
        phase: "uploading",
        stage: "上次传输已中断",
        percent: 50,
        doneBytes: 2048,
        totalBytes: 4096,
        speedBytesPerSec: 0,
        doneFiles: 60,
        totalFiles: 120,
        versionId: "v-3",
        archiveReady: true,
        stagingBytes: 0,
        uploadedParts: 1,
        totalParts: 2,
        errorMessage: null,
        canCancel: false,
        canRetry: true,
        canDiscard: true,
        createdAt: 1735005400,
        updatedAt: 1735005500,
      },
    ];

    const pinia = createPinia();
    const wrapper = mount(App, {
      attachTo: document.body,
      global: { plugins: [pinia] },
    });
    await flushPromises();

    // 追加 1 条纯内存 save_sync 完成任务 + 1 条通知历史
    mockCtrl.emit(APP_EVENTS.SYNC_TRANSFER_PROGRESS, {
      transferId: "tx-save-done",
      gameId: "hollow_knight",
      gameName: "Hollow Knight",
      direction: "push",
      kind: "save_sync",
      stage: "自动云同步：已推送 2 个存档对象",
      doneBytes: 0,
      totalBytes: 0,
      percent: 100,
      status: "done",
    });
    await flushPromises();

    await wrapper.find('[data-testid="notification-center-btn"]').trigger("click");
    await flushPromises();

    // 1. 单条关闭已完成本体任务：立即移除并同步删除磁盘持久化记录
    const singleDismiss = wrapper.find('[data-testid="notif-dismiss-task-tx-done-upload"]');
    expect(singleDismiss.exists()).toBe(true);
    expect(wrapper.find('[data-testid="notif-dismiss-task-tx-interrupted-keep"]').exists()).toBe(false);
    await singleDismiss.trigger("click");
    await flushPromises();
    expect(
      mockCtrl.invocations.some(
        (i) => i.cmd === "body_ext_discard_transfer" && i.args?.transferId === "tx-done-upload",
      ),
    ).toBe(true);
    expect(wrapper.find('[data-testid="notif-task-tx-done-upload"]').exists()).toBe(false);

    // 2. 顶部「一键清空」：清空通知历史 + 其余已完成任务（并删除磁盘记录），但严格保留可续传中断任务
    await wrapper.find('[data-testid="notif-clear-all"]').trigger("click");
    await flushPromises();
    expect(
      mockCtrl.invocations.some(
        (i) => i.cmd === "body_ext_discard_transfer" && i.args?.transferId === "tx-done-install",
      ),
    ).toBe(true);
    expect(
      mockCtrl.invocations.some(
        (i) => i.cmd === "body_ext_discard_transfer" && i.args?.transferId === "tx-save-done",
      ),
    ).toBe(false);
    expect(
      mockCtrl.invocations.some(
        (i) => i.cmd === "body_ext_discard_transfer" && i.args?.transferId === "tx-interrupted-keep",
      ),
    ).toBe(false);

    const notifications = useNotificationsStore(pinia);
    expect(notifications.tasks.map((t) => t.transferId)).toEqual(["tx-interrupted-keep"]);
    expect(notifications.history).toHaveLength(0);
    expect(notifications.unreadCount).toBe(0);
    // 仅剩 interrupted（即便 stagingBytes===0）时，不应再误显示「清理已完成」按钮
    expect(wrapper.find('[data-testid="notif-clear-tasks"]').exists()).toBe(false);
    wrapper.unmount();
  });

  it("does not emit notifications on normal game launch and keeps toast.flash out of NotificationCenter history", async () => {
    const pinia = createPinia();
    const wrapper = mount(App, {
      attachTo: document.body,
      global: { plugins: [pinia] },
    });
    await flushPromises();

    useLibraryStore(pinia).selectGame("hollow_knight");
    await flushPromises();

    const notifications = useNotificationsStore(pinia);
    const toast = useToastStore(pinia);

    // 正常点击启动游戏：既不弹常规通知，也不污染通知中心历史与未读角标
    const launchBtn = wrapper
      .findAll("button")
      .find((b) => b.text().includes("启动游戏"));
    expect(launchBtn).toBeDefined();
    await launchBtn!.trigger("click");
    await flushPromises();
    expect(
      mockCtrl.invocations.some(
        (i) => i.cmd === "session_launch_game" && i.args?.gameId === "hollow_knight",
      ),
    ).toBe(true);
    expect(notifications.history).toHaveLength(0);
    expect(notifications.unreadCount).toBe(0);
    expect(toast.items).toHaveLength(0);

    // toast.flash 仅展示短暂轻提示，绝不写入通知中心历史或增加未读数
    toast.flash("已忽略该条规则建议", "info", 0);
    await flushPromises();
    expect(toast.items.some((t) => t.message === "已忽略该条规则建议")).toBe(true);
    expect(notifications.history).toHaveLength(0);
    expect(notifications.unreadCount).toBe(0);

    // FullLearning 结束但未识别到存档时，应输出清晰的诊断提示而非误导性的「存档无变化」
    mockCtrl.emit(APP_EVENTS.SESSION_EXITED, {
      sessionId: "sess-learn-empty",
      gameId: "hollow_knight",
      exitSnapshotId: null,
      learningEmpty: true,
      trackedPidCount: 3,
      filteredNoiseCount: 12,
    });
    await flushPromises();
    expect(wrapper.text()).toContain("首玩学习结束但未识别到有效存档");
    expect(wrapper.text()).toContain("追踪 3 个进程");
    wrapper.unmount();
  });

  it("keeps concurrent running task order and TopBar progress stable across alternating ticks", async () => {
    vi.useFakeTimers();
    try {
      vi.setSystemTime(new Date("2026-12-26T11:36:00Z"));
      const pinia = createPinia();
      const wrapper = mount(App, {
        attachTo: document.body,
        global: { plugins: [pinia] },
      });
      await flushPromises();

      // 先启动任务 A，再启动任务 B
      mockCtrl.emit(APP_EVENTS.SYNC_TRANSFER_PROGRESS, {
        transferId: "tx-a",
        gameId: "coinpussy",
        gameName: "CoinPussy",
        direction: "push",
        kind: "body_upload",
        phase: "uploading",
        stage: "正在分卷上传纯净本体 (61%)",
        doneBytes: 260,
        totalBytes: 800,
        percent: 61,
        status: "running",
      });
      vi.advanceTimersByTime(1000);
      mockCtrl.emit(APP_EVENTS.SYNC_TRANSFER_PROGRESS, {
        transferId: "tx-b",
        gameId: "rpgm-mirai",
        gameName: "傻乎乎主播蔚来！",
        direction: "push",
        kind: "body_upload",
        phase: "uploading",
        stage: "正在分卷上传纯净本体 (45%)",
        doneBytes: 84,
        totalBytes: 693,
        percent: 45,
        status: "running",
      });
      await flushPromises();

      await wrapper.find('[data-testid="notification-center-btn"]').trigger("click");
      await flushPromises();

      const notifications = useNotificationsStore(pinia);
      const topBtn = wrapper.find('[data-testid="notification-center-btn"]');
      expect(notifications.tasks.map((t) => t.transferId)).toEqual(["tx-a", "tx-b"]);
      expect(topBtn.text()).toContain("上传中 61%");
      expect(topBtn.text()).toContain("+1");

      // 任务 B 推送更新（updatedAt 晚于任务 A）：卡片顺序与顶栏主任务绝不可跳动互换
      vi.advanceTimersByTime(500);
      mockCtrl.emit(APP_EVENTS.SYNC_TRANSFER_PROGRESS, {
        transferId: "tx-b",
        gameId: "rpgm-mirai",
        gameName: "傻乎乎主播蔚来！",
        direction: "push",
        kind: "body_upload",
        phase: "uploading",
        stage: "正在分卷上传纯净本体 (47%)",
        doneBytes: 120,
        totalBytes: 693,
        percent: 47,
        status: "running",
      });
      await flushPromises();

      expect(notifications.tasks.map((t) => t.transferId)).toEqual(["tx-a", "tx-b"]);
      const renderedCards = wrapper.findAll('[data-testid^="notif-task-tx-"]');
      expect(renderedCards.map((c) => c.attributes("data-testid"))).toEqual([
        "notif-task-tx-a",
        "notif-task-tx-b",
      ]);
      expect(topBtn.text()).toContain("上传中 61%");

      // 任务 A 推送更新后仍稳居首位
      vi.advanceTimersByTime(500);
      mockCtrl.emit(APP_EVENTS.SYNC_TRANSFER_PROGRESS, {
        transferId: "tx-a",
        gameId: "coinpussy",
        gameName: "CoinPussy",
        direction: "push",
        kind: "body_upload",
        phase: "uploading",
        stage: "正在分卷上传纯净本体 (63%)",
        doneBytes: 290,
        totalBytes: 800,
        percent: 63,
        status: "running",
      });
      await flushPromises();
      expect(notifications.tasks.map((t) => t.transferId)).toEqual(["tx-a", "tx-b"]);
      expect(topBtn.text()).toContain("上传中 63%");

      // 任务 A 完成后自动落到进行中的任务 B 下方，顶栏平滑切到任务 B
      vi.advanceTimersByTime(500);
      mockCtrl.emit(APP_EVENTS.SYNC_TRANSFER_PROGRESS, {
        transferId: "tx-a",
        gameId: "coinpussy",
        gameName: "CoinPussy",
        direction: "push",
        kind: "body_upload",
        phase: "done",
        stage: "纯净本体上传完成",
        doneBytes: 800,
        totalBytes: 800,
        percent: 100,
        status: "done",
      });
      await flushPromises();
      expect(notifications.tasks.map((t) => t.transferId)).toEqual(["tx-b", "tx-a"]);
      expect(topBtn.text()).toContain("上传中 47%");
      wrapper.unmount();
    } finally {
      vi.useRealTimers();
    }
  });
});
