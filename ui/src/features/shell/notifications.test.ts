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
      doneFiles: 120,
      totalFiles: 120,
      percent: 65,
      status: "running",
    });
    await flushPromises();

    // 1. GameEnvTab 内联进度条实时展示进度与字节数
    const inlineBar = wrapper.find('[data-testid="body-upload-progress"]');
    expect(inlineBar.exists()).toBe(true);
    expect(inlineBar.text()).toContain("65%");
    expect(inlineBar.text()).toContain("正在上传到云端");
    expect(inlineBar.text()).toContain("26.0 MB / 40.0 MB");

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
    expect(panel.text()).toContain("当前没有传输或打包任务");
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
});
