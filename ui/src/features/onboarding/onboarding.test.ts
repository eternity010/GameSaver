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

describe("Onboarding: Zero-Copy Scan & Global Drag-Drop", () => {
  beforeEach(() => {
    mockCtrl.reset();
    document.body.innerHTML = "";
    setActivePinia(createPinia());
  });

  afterEach(() => {
    document.body.innerHTML = "";
  });

  it("renders library overview and supports zero-copy scan + register dialog", async () => {
    const wrapper = mount(App, {
      attachTo: document.body,
      global: { plugins: [createPinia()] },
    });
    await flushPromises();

    expect(wrapper.text()).toContain("Hollow Knight");
    expect(wrapper.text()).toContain("Daemon 内核遥测就绪");

    const addBtn = wrapper.findAll("button").find((b) => b.text().includes("添加 / 扫描游戏"));
    expect(addBtn).toBeTruthy();
    await addBtn!.trigger("click");
    await flushPromises();

    const scanTab = Array.from(document.body.querySelectorAll("button")).find((b) =>
      b.textContent?.includes("一键扫描游戏库"),
    );
    scanTab?.dispatchEvent(new MouseEvent("mousedown", { bubbles: true, button: 0 }));
    scanTab?.click();
    await flushPromises();

    const input = document.body.querySelector<HTMLInputElement>(
      'input[placeholder*="SteamLibrary"]',
    );
    expect(input).toBeTruthy();
    input!.value = "D:\\SteamLibrary";
    input!.dispatchEvent(new Event("input"));

    const scanBtn = Array.from(document.body.querySelectorAll("button")).find(
      (b) => b.textContent?.trim() === "扫描",
    );
    expect(scanBtn).toBeTruthy();
    scanBtn!.click();
    await flushPromises();

    expect(document.body.textContent).toContain("Celeste");
    expect(document.body.textContent).toContain("L0 知识库直通");

    const submitBtn = Array.from(document.body.querySelectorAll("button")).find((b) =>
      b.textContent?.includes("零拷贝纳管已选"),
    );
    submitBtn!.click();
    await flushPromises();

    expect(mockCtrl.invocations.some((i) => i.cmd === "library_register_games")).toBe(true);
    wrapper.unmount();
  });

  it("opens AddOrScanDialog and probes dropped .exe launch files via library_probe_paths", async () => {
    const pinia = createPinia();
    const wrapper = mount(App, {
      attachTo: document.body,
      global: { plugins: [pinia] },
    });
    await flushPromises();

    useLibraryStore(pinia).openDialogWithDroppedPaths([
      "E:\\Steam\\steamapps\\common\\Probably Stolen\\Probably Stolen.exe",
    ]);
    await flushPromises();

    const probeCall = mockCtrl.invocations.find((i) => i.cmd === "library_probe_paths");
    expect(probeCall?.args).toEqual({
      paths: ["E:\\Steam\\steamapps\\common\\Probably Stolen\\Probably Stolen.exe"],
    });
    expect(document.body.textContent).toContain("Probably Stolen");
    expect(document.body.textContent).toContain("L1 引擎直通");
    wrapper.unmount();
  });

  it("displays include globs next to <gameRoot> in ScanResultList so root-level save rules are clear", async () => {
    mockCtrl.handlers.library_probe_paths = () => [
      {
        suggestedGameId: "lovelymoment-a1b2c3d4",
        identityBasis: "normalized_title",
        identityDetail: "规范化标题指纹「人妻LovelyMoment」",
        displayName: "人妻LovelyMoment",
        installRoot: "E:\\Games\\LovelyMoment",
        executableRel: "人妻LovelyMoment.exe",
        platformSource: "local",
        platformAppId: null,
        recognition: {
          tier: "l1_plugin",
          confidence: 88,
          direct_activate: true,
          rule: {
            schema_version: 2,
            game_id: "lovelymoment-a1b2c3d4",
            source: "engine_plugin",
            confidence: 88,
            scopes: [
              {
                kind: "file",
                id: "portable-root-saves-1",
                root: "<gameRoot>",
                policy: "include_globs",
                include: ["*.sav"],
                exclude: [],
                max_file_bytes: 67108864,
                max_file_count: 2000,
              },
            ],
            notes: [],
          },
          prior_hint_roots: [],
          reason: "L1 便携根目录强扩展名存档识别",
        },
      },
    ];

    const pinia = createPinia();
    const wrapper = mount(App, {
      attachTo: document.body,
      global: { plugins: [pinia] },
    });
    await flushPromises();

    useLibraryStore(pinia).openDialogWithDroppedPaths([
      "E:\\Games\\LovelyMoment\\人妻LovelyMoment.exe",
    ]);
    await flushPromises();

    expect(document.body.textContent).toContain("<gameRoot> (*.sav)");
    expect(document.body.textContent).toContain("lovelymoment-a1b2c3d4");
    wrapper.unmount();
  });
});
