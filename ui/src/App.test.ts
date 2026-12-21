import { flushPromises, mount } from "@vue/test-utils";
import { createPinia, setActivePinia } from "pinia";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { APP_EVENTS } from "./api/events";
import { createMockTauriController, makeSampleWorkbench } from "./test/tauriMock";

const mockCtrl = createMockTauriController();

vi.mock("@tauri-apps/api/core", () => ({
  invoke: (cmd: string, args?: Record<string, unknown>) => {
    mockCtrl.invocations.push({ cmd, args });
    const fn = mockCtrl.handlers[cmd];
    if (!fn) {
      return Promise.reject(new Error(`Unhandled mock command: ${cmd}`));
    }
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

import App from "./App.vue";
import { useLibraryStore } from "./stores/library";
import { useVaultStore } from "./stores/vault";

describe("GameSaver v2 Frontend Real-DOM Integration", () => {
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

    // 打开「添加 / 扫描游戏」Reka Portal 弹窗
    const addBtn = wrapper.findAll("button").find((b) => b.text().includes("添加 / 扫描游戏"));
    expect(addBtn).toBeTruthy();
    await addBtn!.trigger("click");
    await flushPromises();

    // 切到「一键扫描游戏库 / 合集目录」标签页（Reka TabsTrigger 响应 mousedown/focus）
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

  it("handles live session events, collapsible autosaves, diff drawer, and Reka AlertDialog restore", async () => {
    const pinia = createPinia();
    const wrapper = mount(App, {
      attachTo: document.body,
      global: { plugins: [pinia] },
    });
    await flushPromises();

    const library = useLibraryStore(pinia);
    library.selectGame("hollow_knight");
    await flushPromises();

    // 1. 验证可折叠局内热备组默认折叠，点击后展开两条 autosave
    const groupBtn = wrapper.find('[data-testid="autosave-group-auto-snap-hk-auto-2"]');
    expect(groupBtn.exists()).toBe(true);
    expect(groupBtn.text()).toContain("共 2 次无锁增量自动备份");
    expect(wrapper.text()).not.toContain("#snap-hk-a");
    await groupBtn.trigger("click");
    expect(wrapper.text()).toContain("增量实占");

    // 2. 触发实时 ETW 会话事件：started -> hot-snapshot -> exited
    mockCtrl.emit(APP_EVENTS.SESSION_STARTED, {
      sessionId: "sess-live-1",
      gameId: "hollow_knight",
      pid: 4321,
      mode: "GuardAndAdapt",
    });
    await flushPromises();
    expect(wrapper.find('[data-testid="live-session-pill"]').text()).toContain("守护运行中");

    mockCtrl.emit(APP_EVENTS.SESSION_HOT_SNAPSHOT, {
      gameId: "hollow_knight",
      snapshotId: "snap-hk-auto-3",
      createdAt: 1735000600,
      storedBytes: 12000,
    });
    await flushPromises();
    expect(wrapper.find('[data-testid="live-session-pill"]').text()).toContain("热备 1 次");

    mockCtrl.emit(APP_EVENTS.SESSION_EXITED, {
      sessionId: "sess-live-1",
      gameId: "hollow_knight",
      exitSnapshotId: "snap-hk-003",
    });
    await flushPromises();
    expect(wrapper.find('[data-testid="live-session-pill"]').exists()).toBe(false);

    // 3. 点击差异按钮打开 Reka Portal SnapshotDiffDrawer
    await wrapper.find('[data-testid="diff-snap-snap-hk-002"]').trigger("click");
    await flushPromises();
    const drawer = document.body.querySelector('[data-testid="snapshot-diff-drawer"]');
    expect(drawer).toBeTruthy();
    expect(drawer!.textContent).toContain("user1.dat");
    expect(drawer!.textContent).toContain("Team Cherry");

    // 关闭抽屉后再测 AlertDialog 恢复确认
    const closeDrawer = drawer!.querySelector<HTMLButtonElement>('button[aria-label="关闭差异抽屉"]');
    closeDrawer?.click();
    await flushPromises();

    await wrapper.find('[data-testid="restore-snap-snap-hk-001"]').trigger("click");
    await flushPromises();
    const confirmDialog = document.body.querySelector('[data-testid="vault-confirm-dialog"]');
    expect(confirmDialog).toBeTruthy();
    const proceedBtn = confirmDialog!.querySelector<HTMLButtonElement>(
      '[data-testid="vault-confirm-proceed-btn"]',
    );
    proceedBtn!.click();
    await flushPromises();

    expect(mockCtrl.invocations.some((i) => i.cmd === "vault_restore_snapshot")).toBe(true);
    wrapper.unmount();
  });

  it("guards against fast game switching race conditions using loadGeneration", async () => {
    let resolveGameA!: (val: unknown) => void;
    const delayedGameA = new Promise((res) => {
      resolveGameA = res;
    });

    mockCtrl.handlers.vault_get_workbench = (args) => {
      const id = String(args?.gameId ?? "");
      if (id === "hollow_knight") return delayedGameA;
      return makeSampleWorkbench(id);
    };

    const pinia = createPinia();
    const vault = useVaultStore(pinia);

    // 先触发 Game A（延迟返回），随即立刻切换到 Game B（立即返回）
    const pA = vault.loadWorkbench("hollow_knight");
    const pB = vault.loadWorkbench("elden_ring");
    await pB;
    expect(vault.loadedGameId).toBe("elden_ring");
    expect(vault.game?.display_name).toBe("Elden Ring");

    // 此时迟到的 Game A 响应到达，应被 loadGeneration 静默丢弃，不得覆盖 Game B
    resolveGameA(makeSampleWorkbench("hollow_knight"));
    await pA;
    expect(vault.loadedGameId).toBe("elden_ring");
    expect(vault.game?.display_name).toBe("Elden Ring");
  });

  it("opens side-by-side ConflictResolveDialog and resolves via SplitIntoIndependentBranch", async () => {
    const pinia = createPinia();
    const wrapper = mount(App, {
      attachTo: document.body,
      global: { plugins: [pinia] },
    });
    await flushPromises();

    useLibraryStore(pinia).selectGame("elden_ring");
    await flushPromises();

    expect(wrapper.find('[data-testid="banner-conflict"]').exists()).toBe(true);
    await wrapper.find('[data-testid="open-conflict-btn"]').trigger("click");
    await flushPromises();

    const dialog = document.body.querySelector('[data-testid="conflict-resolve-dialog"]');
    expect(dialog).toBeTruthy();
    expect(dialog!.textContent).toContain("conflict/main-from-deck");
    expect(dialog!.textContent).toContain("ER0000.sl2");

    const splitBtn = dialog!.querySelector<HTMLButtonElement>(
      '[data-testid="resolve-split-branch-btn"]',
    );
    splitBtn!.click();
    await flushPromises();

    const resolveCall = mockCtrl.invocations.find((i) => i.cmd === "sync_resolve_conflict");
    expect(resolveCall).toBeTruthy();
    expect(resolveCall?.args?.choice).toEqual({
      SplitIntoIndependentBranch: { new_branch_name: "alt-run" },
    });
    wrapper.unmount();
  });

  it("renders L3 RuleSuggestionSheet Chinese score factors and accepts rule", async () => {
    const pinia = createPinia();
    const wrapper = mount(App, {
      attachTo: document.body,
      global: { plugins: [pinia] },
    });
    await flushPromises();

    useLibraryStore(pinia).selectGame("indie_mystery");
    await flushPromises();

    expect(wrapper.find('[data-testid="banner-suggestion"]').exists()).toBe(true);
    await wrapper.find('[data-testid="open-suggestion-btn"]').trigger("click");
    await flushPromises();

    const sheet = document.body.querySelector('[data-testid="rule-suggestion-sheet"]');
    expect(sheet).toBeTruthy();
    expect(sheet!.textContent).toContain("检测到游戏原子替换落盘");
    expect(sheet!.textContent).toContain("已自动过滤 14 处日志 / Shader 缓存噪音");

    const acceptBtn = sheet!.querySelector<HTMLButtonElement>(
      '[data-testid="accept-suggestion-btn"]',
    );
    acceptBtn!.click();
    await flushPromises();

    const applyCall = mockCtrl.invocations.find((i) => i.cmd === "vault_apply_rule");
    expect(applyCall).toBeTruthy();
    expect(applyCall?.args?.suggestionId).toBe("sugg-indie-1");
    wrapper.unmount();
  });

  it("toggles optional Body Archive Extension visibility from SettingsPage", async () => {
    const pinia = createPinia();
    const wrapper = mount(App, {
      attachTo: document.body,
      global: { plugins: [pinia] },
    });
    await flushPromises();

    // 默认隐藏「本体云库」
    expect(wrapper.text()).not.toContain("本体云库");

    useLibraryStore(pinia).setView("settings");
    await flushPromises();

    const bodySwitch = wrapper.find('[data-testid="switch-body-ext"]');
    expect(bodySwitch.exists()).toBe(true);
    await bodySwitch.trigger("click");
    await flushPromises();

    // 开启后顶部导航动态出现「本体云库」
    expect(wrapper.text()).toContain("本体云库");
    wrapper.unmount();
  });

  it("supports Baidu Netdisk one-click OAuth flow, remote test/reset, and remote deletion", async () => {
    const pinia = createPinia();
    const wrapper = mount(App, {
      attachTo: document.body,
      global: { plugins: [pinia] },
    });
    await flushPromises();

    useLibraryStore(pinia).setView("sync");
    await flushPromises();

    // 默认优先展示百度网盘且默认不勾选端到端加密（免口令明文直连）
    const nameInput = wrapper.find('[data-testid="remote-name-input"]');
    await nameInput.setValue("我的百度网盘");

    await wrapper.find('[data-testid="baidu-app-key"]').setValue("my-app-key");
    await wrapper.find('[data-testid="baidu-secret-key"]').setValue("my-secret-key");
    const redirectVal = (
      wrapper.find('[data-testid="baidu-redirect-uri"]').element as HTMLInputElement
    ).value;
    expect(redirectVal).toBe("http://127.0.0.1:49173/baidu/oauth/callback");

    await wrapper.find('[data-testid="baidu-oauth-btn"]').trigger("click");
    await flushPromises();

    expect(wrapper.find('[data-testid="baidu-auth-ready"]').text()).toContain("自动续期");
    const authCall = mockCtrl.invocations.find((i) => i.cmd === "sync_baidu_oauth_authorize");
    expect(authCall?.args).toEqual({
      appKey: "my-app-key",
      secretKey: "my-secret-key",
      redirectUri: "http://127.0.0.1:49173/baidu/oauth/callback",
    });

    const saveBtn = wrapper.findAll("button").find((b) => b.text().includes("保存远端配置"));
    expect(saveBtn).toBeTruthy();
    await saveBtn!.trigger("click");
    await flushPromises();

    const saveCall = mockCtrl.invocations.find((i) => i.cmd === "sync_save_remote");
    expect(saveCall).toBeTruthy();
    const saveInput = saveCall?.args?.input as {
      e2eEnabled: boolean;
      config: { kind: string; params: Record<string, unknown> };
    };
    expect(saveInput.e2eEnabled).toBe(false);
    expect(saveInput.config.kind).toBe("baidu");
    expect(saveInput.config.params.access_token).toBe("bd-access-token-ok");
    expect(saveInput.config.params.refresh_token).toBe("bd-refresh-token-ok");
    expect(saveInput.config.params.remote_root).toBe("/apps/GameSaver/v2");

    // 测试已配置远端的连通性检测 -> 模式冲突提示 -> 重置云端标记 & 删除远端
    await wrapper.find('[data-testid="test-remote-remote-1"]').trigger("click");
    await flushPromises();
    expect(wrapper.text()).toContain("云端目录已有加密仓库标记");

    await wrapper.find('[data-testid="reset-repo-remote-1"]').trigger("click");
    await flushPromises();
    document.body
      .querySelector<HTMLButtonElement>('[data-testid="remote-confirm-proceed-btn"]')!
      .click();
    await flushPromises();
    expect(mockCtrl.invocations.some((i) => i.cmd === "sync_reset_remote_repo")).toBe(true);

    await wrapper.find('[data-testid="delete-remote-remote-1"]').trigger("click");
    await flushPromises();
    document.body
      .querySelector<HTMLButtonElement>('[data-testid="remote-confirm-proceed-btn"]')!
      .click();
    await flushPromises();
    expect(mockCtrl.invocations.some((i) => i.cmd === "sync_delete_remote")).toBe(true);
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

  it("displays persistent cloud sync status, in-flight loading state, snapshot cloud badge, and detailed outcome", async () => {
    let finishSync!: (val: unknown) => void;
    mockCtrl.handlers.sync_run_game = () =>
      new Promise((resolve) => {
        finishSync = resolve;
      });

    const pinia = createPinia();
    const wrapper = mount(App, {
      attachTo: document.body,
      global: { plugins: [pinia] },
    });
    await flushPromises();

    useLibraryStore(pinia).selectGame("hollow_knight");
    await flushPromises();

    // 1. 持久化状态条与快照行上的「云端最新」徽章均可见
    expect(wrapper.find('[data-testid="sync-status-badge"]').text()).toContain("已与云端同步");
    expect(wrapper.find('[data-testid="cloud-synced-pill-snap-hk-002"]').text()).toContain(
      "云端最新 (NAS WebDAV)",
    );

    // 2. 点击「同步当前分支」：按钮进入禁用与「正在同步...」状态，并响应实时进度事件
    const syncBtn = wrapper.find('[data-testid="sync-branch-btn"]');
    await syncBtn.trigger("click");
    await flushPromises();
    expect(syncBtn.text()).toContain("正在同步...");
    expect((syncBtn.element as HTMLButtonElement).disabled).toBe(true);

    mockCtrl.emit(APP_EVENTS.SYNC_TRANSFER_PROGRESS, {
      transferId: "t-1",
      gameId: "hollow_knight",
      direction: "push",
      stage: "正在连接云端并比对分支快照...",
      doneBytes: 0,
      totalBytes: 0,
    });
    await flushPromises();
    expect(wrapper.find('[data-testid="sync-status-badge"]').text()).toContain(
      "正在连接云端并比对分支快照...",
    );

    // 3. 同步完成后展示精确结果（分片/对象/清单数量）
    finishSync({
      game_id: "hollow_knight",
      branch_name: "main",
      outcome: {
        Pushed: {
          tip_snapshot_id: "snap-hk-002",
          uploaded_packs: 1,
          uploaded_objects: 29,
          uploaded_manifests: 1,
        },
      },
    });
    await flushPromises();

    expect(wrapper.find('[data-testid="sync-last-feedback"]').text()).toContain(
      "上传 1 个打包分片、29 个对象、1 份清单",
    );

    // 4. 点击「检查云端」调用 sync_inspect_game 并反馈检查结果
    await wrapper.find('[data-testid="inspect-cloud-btn"]').trigger("click");
    await flushPromises();
    expect(mockCtrl.invocations.some((i) => i.cmd === "sync_inspect_game")).toBe(true);
    expect(wrapper.find('[data-testid="sync-last-feedback"]').text()).toContain("已是最新");
    wrapper.unmount();
  });
});
