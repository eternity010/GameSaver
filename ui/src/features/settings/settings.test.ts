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

  it("toggles optional Body Archive Extension visibility from SettingsPage", async () => {
    const pinia = createPinia();
    const wrapper = mount(App, {
      attachTo: document.body,
      global: { plugins: [pinia] },
    });
    await flushPromises();

    expect(wrapper.text()).not.toContain("本体云库");

    useLibraryStore(pinia).setView("settings");
    await flushPromises();

    const bodySwitch = wrapper.find('[data-testid="switch-body-ext"]');
    expect(bodySwitch.exists()).toBe(true);
    await bodySwitch.trigger("click");
    await flushPromises();

    expect(wrapper.text()).toContain("本体云库");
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
});
