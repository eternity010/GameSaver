import { flushPromises, mount } from "@vue/test-utils";
import { createPinia, setActivePinia } from "pinia";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { createMockTauriController } from "../../test/tauriMock";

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

describe("Settings: Optional Extensions & System Policies", () => {
  beforeEach(() => {
    mockCtrl.reset();
    document.body.innerHTML = "";
    setActivePinia(createPinia());
  });

  afterEach(() => {
    document.body.innerHTML = "";
  });

  it("keeps clean 3-tab Steam-like navigation and allows toggling cloud body module from SettingsPage", async () => {
    const pinia = createPinia();
    const wrapper = mount(App, {
      attachTo: document.body,
      global: { plugins: [pinia] },
    });
    await flushPromises();

    // 极简 3 导航：游戏库 / 云同步 / 设置（不再有重复的「本体云库」顶部导航）
    const headerText = wrapper.find("header").text();
    expect(headerText).toContain("游戏库");
    expect(headerText).toContain("云同步");
    expect(headerText).toContain("设置");
    expect(headerText).not.toContain("本体云库");

    useLibraryStore(pinia).setView("settings");
    await flushPromises();

    const bodySwitch = wrapper.find('[data-testid="switch-body-ext"]');
    expect(bodySwitch.exists()).toBe(true);
    expect(bodySwitch.attributes("data-state")).toBe("checked");

    // 可手动关闭并持久化
    await bodySwitch.trigger("click");
    await flushPromises();
    expect(bodySwitch.attributes("data-state")).toBe("unchecked");

    // 再次打开恢复开启
    await bodySwitch.trigger("click");
    await flushPromises();
    expect(bodySwitch.attributes("data-state")).toBe("checked");
    wrapper.unmount();
  });

  it("saves unified managed standalone library root directory from SettingsPage", async () => {
    const pinia = createPinia();
    const wrapper = mount(App, {
      attachTo: document.body,
      global: { plugins: [pinia] },
    });
    await flushPromises();

    useLibraryStore(pinia).setView("settings");
    await flushPromises();

    const rootInput = wrapper.find('[data-testid="managed-library-root-input"]');
    expect(rootInput.exists()).toBe(true);
    await rootInput.setValue("E:\\MyUnifiedGames");
    await wrapper.find('[data-testid="save-managed-root-btn"]').trigger("click");
    await flushPromises();

    const updateCall = mockCtrl.invocations
      .filter((i) => i.cmd === "settings_update")
      .pop();
    expect((updateCall?.args?.settings as { managedLibraryRoot?: string })?.managedLibraryRoot).toBe(
      "E:\\MyUnifiedGames",
    );
    wrapper.unmount();
  });

  it("enables auto-sync-on-exit by default and persists toggle changes", async () => {
    const pinia = createPinia();
    const wrapper = mount(App, {
      attachTo: document.body,
      global: { plugins: [pinia] },
    });
    await flushPromises();

    useLibraryStore(pinia).setView("settings");
    await flushPromises();

    const exitSyncSwitch = wrapper.find('[data-testid="switch-auto-sync-on-exit"]');
    expect(exitSyncSwitch.exists()).toBe(true);
    expect(exitSyncSwitch.attributes("data-state")).toBe("checked");

    await exitSyncSwitch.trigger("click");
    await flushPromises();
    const lastUpdate = mockCtrl.invocations
      .filter((i) => i.cmd === "settings_update")
      .pop();
    expect((lastUpdate?.args?.settings as { autoSyncOnExit?: boolean })?.autoSyncOnExit).toBe(
      false,
    );
    wrapper.unmount();
  });

  it("keeps numeric drafts isolated from store so clearing an input does not corrupt switch updates, and clamps out-of-range values on save", async () => {
    const pinia = createPinia();
    const wrapper = mount(App, {
      attachTo: document.body,
      global: { plugins: [pinia] },
    });
    await flushPromises();

    useLibraryStore(pinia).setView("settings");
    await flushPromises();

    // 1. 清空冷却时间输入框后切换无关开关，绝不可把空字符串/NaN 传给后端
    const cooldownInput = wrapper.find('[data-testid="input-cooldown-sec"]');
    await cooldownInput.setValue("");
    await wrapper.find('[data-testid="switch-auto-sync-on-exit"]').trigger("click");
    await flushPromises();

    const afterSwitch = mockCtrl.invocations
      .filter((i) => i.cmd === "settings_update")
      .pop()?.args?.settings as { hotSnapshotCooldownSec?: unknown; autoSyncOnExit?: boolean };
    expect(typeof afterSwitch?.hotSnapshotCooldownSec).toBe("number");
    expect(afterSwitch?.hotSnapshotCooldownSec).toBe(60);
    expect(afterSwitch?.autoSyncOnExit).toBe(false);

    // 2. 输入越界值 3 后点击保存策略，应安全钳位至下限 15
    await cooldownInput.setValue("3");
    await wrapper.find('[data-testid="save-numeric-policy-btn"]').trigger("click");
    await flushPromises();

    const afterSave = mockCtrl.invocations
      .filter((i) => i.cmd === "settings_update")
      .pop()?.args?.settings as { hotSnapshotCooldownSec?: number };
    expect(afterSave?.hotSnapshotCooldownSec).toBe(15);
    wrapper.unmount();
  });
});
