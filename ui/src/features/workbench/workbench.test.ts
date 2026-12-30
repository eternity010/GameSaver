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
import { useVaultStore } from "../../stores/vault";

describe("GameWorkbench: Live Session, Timeline, Sync Status, Conflicts & L3 Rules", () => {
  beforeEach(() => {
    mockCtrl.reset();
    document.body.innerHTML = "";
    setActivePinia(createPinia());
  });

  afterEach(() => {
    document.body.innerHTML = "";
  });

  it("handles live session events, collapsible autosaves, diff drawer, and Reka AlertDialog restore", async () => {
    const pinia = createPinia();
    const wrapper = mount(App, {
      attachTo: document.body,
      global: { plugins: [pinia] },
    });
    await flushPromises();

    useLibraryStore(pinia).selectGame("hollow_knight");
    await flushPromises();

    const groupBtn = wrapper.find('[data-testid="autosave-group-auto-snap-hk-auto-2"]');
    expect(groupBtn.exists()).toBe(true);
    expect(groupBtn.text()).toContain("共 2 次无锁增量自动备份");
    await groupBtn.trigger("click");
    expect(wrapper.text()).toContain("增量实占");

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

    await wrapper.find('[data-testid="diff-snap-snap-hk-002"]').trigger("click");
    await flushPromises();
    const drawer = document.body.querySelector('[data-testid="snapshot-diff-drawer"]');
    expect(drawer).toBeTruthy();
    expect(drawer!.textContent).toContain("user1.dat");

    const closeDrawer = drawer!.querySelector<HTMLButtonElement>('button[aria-label="关闭差异抽屉"]');
    closeDrawer?.click();
    await flushPromises();

    await wrapper.find('[data-testid="restore-snap-snap-hk-001"]').trigger("click");
    await flushPromises();
    const confirmDialog = document.body.querySelector('[data-testid="vault-confirm-dialog"]');
    expect(confirmDialog).toBeTruthy();
    confirmDialog!
      .querySelector<HTMLButtonElement>('[data-testid="vault-confirm-proceed-btn"]')!
      .click();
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

    const pA = vault.loadWorkbench("hollow_knight");
    const pB = vault.loadWorkbench("elden_ring");
    await pB;
    expect(vault.loadedGameId).toBe("elden_ring");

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

    dialog!
      .querySelector<HTMLButtonElement>('[data-testid="resolve-split-branch-btn"]')!
      .click();
    await flushPromises();

    const resolveCall = mockCtrl.invocations.find((i) => i.cmd === "sync_resolve_conflict");
    expect(resolveCall?.args?.choice).toEqual({
      SplitIntoIndependentBranch: { new_branch_name: "alt-run" },
    });
    wrapper.unmount();
  });

  it("renders L3 RuleSuggestionSheet Chinese score factors and accepts rule", async () => {
    const baseWb = makeSampleWorkbench("indie_mystery");
    baseWb.pendingSuggestions = [
      {
        suggestion_id: "sugg-indie-1",
        game_id: "indie_mystery",
        session_id: "sess-1",
        proposed_yaml:
          "schema_version: 2\ngame_id: indie_mystery\nscopes:\n- kind: file\n  root: <winAppData>/IndieMystery/saves\n",
        summary_json: JSON.stringify({
          overall_confidence: 92,
          filtered_noise_count: 14,
          suggested_rule: {
            scopes: [
              {
                kind: "file",
                id: "etw-scope-1",
                root: "<winAppData>/IndieMystery/saves",
                policy: "whole_subtree",
              },
            ],
          },
          file_evaluations: [
            {
              template_path: "<winProgramData>/NVIDIA Corporation/Drs/nvAppTimestamps",
              score: -100,
              verdict: "noise",
              factors: [{ code: "system_dir_veto", delta: -100, reason: "位于系统目录，直接过滤" }],
            },
            {
              template_path: "<winAppData>/IndieMystery/saves/achievements.json",
              score: 50,
              verdict: "confirmed_save",
              factors: [{ code: "save_dir_hint", delta: 20, reason: "位于常见存档语义子目录中" }],
            },
            {
              template_path: "<winAppData>/IndieMystery/saves/slot1.sav",
              score: 94,
              verdict: "confirmed_save",
              factors: [
                { code: "atomic_replace", delta: 28, reason: "检测到游戏原子替换落盘" },
                { code: "save_ext", delta: 25, reason: "典型存档扩展名 .sav" },
              ],
            },
          ],
          registry_evaluations: [],
        }),
        status: "pending",
        created_at: 1735002000,
      },
    ];
    mockCtrl.handlers.vault_get_workbench = () => baseWb;

    const pinia = createPinia();
    const wrapper = mount(App, {
      attachTo: document.body,
      global: { plugins: [pinia] },
    });
    await flushPromises();

    useLibraryStore(pinia).selectGame("indie_mystery");
    await flushPromises();

    await wrapper.find('[data-testid="open-suggestion-btn"]').trigger("click");
    await flushPromises();

    const sheet = document.body.querySelector('[data-testid="rule-suggestion-sheet"]');
    expect(sheet).toBeTruthy();

    // 1. 顶部优先展示真正将被采纳保护的目录与模式
    const scopesSection = sheet!.querySelector('[data-testid="proposed-scopes-section"]');
    expect(scopesSection?.textContent).toContain("<winAppData>/IndieMystery/saves");
    expect(scopesSection?.textContent).toContain("整个子目录");

    // 2. 命中打分明细按高分优先排序（94 分在 50 分前）且噪音默认折叠隐藏
    const matchedSection = sheet!.querySelector('[data-testid="matched-candidates-section"]');
    const matchedText = matchedSection?.textContent ?? "";
    expect(matchedText).toContain("检测到游戏原子替换落盘");
    expect(matchedText.indexOf("slot1.sav")).toBeLessThan(matchedText.indexOf("achievements.json"));
    expect(sheet!.querySelector('[data-testid="noise-details-list"]')).toBeNull();
    expect(sheet!.textContent).toContain("已自动过滤 14 处日志 / Shader 缓存噪音");

    // 3. 按需展开可查看被排除的噪音明细
    sheet!.querySelector<HTMLButtonElement>('[data-testid="toggle-noise-details"]')!.click();
    await flushPromises();
    expect(sheet!.querySelector('[data-testid="noise-details-list"]')?.textContent).toContain(
      "nvAppTimestamps",
    );

    sheet!.querySelector<HTMLButtonElement>('[data-testid="accept-suggestion-btn"]')!.click();
    await flushPromises();

    const applyCall = mockCtrl.invocations.find((i) => i.cmd === "vault_apply_rule");
    expect(applyCall?.args?.suggestionId).toBe("sugg-indie-1");
    wrapper.unmount();
  });

  it("displays persistent cloud sync status, in-flight loading state, snapshot badge, and detailed outcome", async () => {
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

    expect(wrapper.find('[data-testid="sync-status-badge"]').text()).toContain("已与云端同步");
    expect(wrapper.find('[data-testid="cloud-synced-pill-snap-hk-002"]').text()).toContain(
      "云端最新 (NAS WebDAV)",
    );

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

    await wrapper.find('[data-testid="inspect-cloud-btn"]').trigger("click");
    await flushPromises();
    expect(mockCtrl.invocations.some((i) => i.cmd === "sync_inspect_game")).toBe(true);
    expect(wrapper.find('[data-testid="sync-last-feedback"]').text()).toContain("已是最新");
    wrapper.unmount();
  });

  it("auto-hides stale UpToDate sync feedback once a newer local snapshot advances head, and clears running state on exitError", async () => {
    const baseBundle = makeSampleWorkbench("hollow_knight");
    let currentBundle = structuredClone(baseBundle);
    mockCtrl.handlers.vault_get_workbench = () => structuredClone(currentBundle);
    mockCtrl.handlers.sync_run_game = () => ({
      game_id: "hollow_knight",
      branch_name: "main",
      outcome: "UpToDate",
    });

    const pinia = createPinia();
    const wrapper = mount(App, {
      attachTo: document.body,
      global: { plugins: [pinia] },
    });
    await flushPromises();

    useLibraryStore(pinia).selectGame("hollow_knight");
    await flushPromises();

    // 1. 首次同步返回 UpToDate：反馈条显示「已是最新」
    await wrapper.find('[data-testid="sync-branch-btn"]').trigger("click");
    await flushPromises();
    expect(wrapper.find('[data-testid="sync-last-feedback"]').text()).toContain("已是最新");

    // 2. 游戏中产生新 autosave，head 前进且云端落后 -> 顶部徽章变为「本地有新快照待上传」，旧的「已是最新」必须自动消失
    currentBundle = {
      ...currentBundle,
      game: { ...currentBundle.game, head_snapshot_id: "snap-hk-auto-new" },
      branches: currentBundle.branches.map((b) =>
        b.branch_name === "main" ? { ...b, tip_snapshot_id: "snap-hk-auto-new" } : b,
      ),
      syncRefs: currentBundle.syncRefs.map((r) => ({ ...r, inSyncWithHead: false })),
    };
    mockCtrl.emit(APP_EVENTS.SESSION_STARTED, {
      sessionId: "sess-exit-err",
      gameId: "hollow_knight",
      pid: 7777,
      mode: "GuardAndAdapt",
    });
    mockCtrl.emit(APP_EVENTS.SESSION_HOT_SNAPSHOT, {
      gameId: "hollow_knight",
      snapshotId: "snap-hk-auto-new",
      createdAt: 1735000900,
      storedBytes: 2048,
    });
    await flushPromises();

    expect(wrapper.find('[data-testid="sync-status-badge"]').text()).toContain("本地有新快照待上传");
    expect(wrapper.find('[data-testid="sync-last-feedback"]').exists()).toBe(false);

    // 3. 游戏退出但遇退出快照锁死错误：仍必须清除「守护运行中」状态并向用户弹出提示
    expect(wrapper.find('[data-testid="live-session-pill"]').exists()).toBe(true);
    mockCtrl.emit(APP_EVENTS.SESSION_EXITED, {
      sessionId: "sess-exit-err",
      gameId: "hollow_knight",
      exitSnapshotId: null,
      exitError: "存档文件仍被独占占用",
    });
    await flushPromises();

    expect(wrapper.find('[data-testid="live-session-pill"]').exists()).toBe(false);
    expect(wrapper.text()).toContain("存档文件仍被独占占用");
    wrapper.unmount();
  });

  it("shows unruled guidance banner, distinct FullLearning live state, and saves manual rules via RuleEditorDialog", async () => {
    const unruled = structuredClone(makeSampleWorkbench("indie_mystery"));
    unruled.pendingSuggestions = [];
    mockCtrl.handlers.vault_get_workbench = () => structuredClone(unruled);

    const pinia = createPinia();
    const wrapper = mount(App, {
      attachTo: document.body,
      global: { plugins: [pinia] },
    });
    await flushPromises();

    useLibraryStore(pinia).selectGame("indie_mystery");
    await flushPromises();

    // 1. 无规则且无待确认建议时，首页直接展示「待学习 / 手动指定」引导横幅
    expect(wrapper.find('[data-testid="banner-needs-rule"]').exists()).toBe(true);
    expect(wrapper.find('[data-testid="banner-needs-rule"]').text()).toContain("启动游戏并存盘退出");

    // 2. 启动进入 FullLearning 模式时，顶栏徽章与横幅明确提示「自动学习存档中」而非「守护运行中」
    mockCtrl.emit(APP_EVENTS.SESSION_STARTED, {
      sessionId: "sess-learn-live",
      gameId: "indie_mystery",
      pid: 8888,
      mode: "FullLearning",
    });
    await flushPromises();
    expect(wrapper.find('[data-testid="live-session-pill"]').text()).toContain("自动学习存档中");
    expect(wrapper.find('[data-testid="launch-game-btn"]').text()).toContain("正在学习中");
    expect(wrapper.find('[data-testid="banner-learning-active"]').exists()).toBe(true);

    mockCtrl.emit(APP_EVENTS.SESSION_EXITED, {
      sessionId: "sess-learn-live",
      gameId: "indie_mystery",
      exitSnapshotId: null,
    });
    await flushPromises();

    // 3. 点击横幅中的「手动指定存档目录」打开可视化规则编辑器并保存规则
    await wrapper.find('[data-testid="banner-open-rule-editor-btn"]').trigger("click");
    await flushPromises();

    const dialog = document.body.querySelector('[data-testid="rule-editor-dialog"]');
    expect(dialog).toBeTruthy();
    const rootInput = dialog!.querySelector<HTMLInputElement>('[data-testid="rule-file-root-input-0"]')!;
    rootInput.value = "D:\\Games\\IndieMystery\\Saves";
    rootInput.dispatchEvent(new Event("input"));
    await flushPromises();

    dialog!.querySelector<HTMLButtonElement>('[data-testid="save-manual-rule-btn"]')!.click();
    await flushPromises();

    const saveCall = mockCtrl.invocations.find((i) => i.cmd === "vault_save_manual_rule");
    expect(saveCall?.args?.gameId).toBe("indie_mystery");
    expect((saveCall?.args?.scopes as Array<{ root: string }>)[0].root).toBe(
      "D:\\Games\\IndieMystery\\Saves",
    );
    wrapper.unmount();
  });

  it("renders auto-loaded game cover and updates/clears custom cover via CoverPickerDialog", async () => {
    const pinia = createPinia();
    const wrapper = mount(App, {
      attachTo: document.body,
      global: { plugins: [pinia] },
    });
    await flushPromises();

    useLibraryStore(pinia).selectGame("hollow_knight");
    await flushPromises();

    // 1. Steam 缓存封面已自动加载并展示
    expect(wrapper.find('[data-testid="game-cover-img-hollow_knight"]').exists()).toBe(true);

    // 2. 点击工作台封面打开封面设置弹窗，通过 URL 应用自定义封面
    await wrapper.find('[data-testid="hero-cover-edit-btn"]').trigger("click");
    await flushPromises();

    const dialog = document.body.querySelector('[data-testid="cover-picker-dialog"]');
    expect(dialog).toBeTruthy();
    const urlInput = dialog!.querySelector<HTMLInputElement>('[data-testid="cover-url-input"]')!;
    urlInput.value = "https://example.com/hk-cover.jpg";
    urlInput.dispatchEvent(new Event("input"));
    await flushPromises();

    dialog!.querySelector<HTMLButtonElement>('[data-testid="fetch-cover-url-btn"]')!.click();
    await flushPromises();

    const setUrlCall = mockCtrl.invocations.find((i) => i.cmd === "library_set_cover_url");
    expect(setUrlCall?.args).toEqual({
      gameId: "hollow_knight",
      imageUrl: "https://example.com/hk-cover.jpg",
    });

    // 3. 测试前代同款 Ctrl+Alt+S 快捷键预约截屏 + 收到 cover://capture-ready 事件后自动弹出裁剪器
    dialog!.querySelector<HTMLButtonElement>('[data-testid="arm-hotkey-capture-btn"]')!.click();
    await flushPromises();
    expect(mockCtrl.invocations.some((i) => i.cmd === "library_arm_cover_capture")).toBe(true);
    expect(document.body.querySelector('[data-testid="armed-capture-banner"]')).toBeTruthy();

    mockCtrl.emit(APP_EVENTS.COVER_CAPTURE_READY, {
      captureId: "cap-hotkey-1",
      gameId: "hollow_knight",
      dataUrl:
        "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO7+8l8AAAAASUVORK5CYII=",
      width: 1920,
      height: 1080,
    });
    await flushPromises();
    const cropModal = document.body.querySelector('[data-testid="cover-crop-modal"]');
    expect(cropModal).toBeTruthy();
    cropModal!.querySelector<HTMLButtonElement>('[data-testid="confirm-crop-btn"]')!.click();
    await flushPromises();
    expect(mockCtrl.invocations.some((i) => i.cmd === "library_set_cover_data_url")).toBe(true);

    const reopenedDialog = document.body.querySelector('[data-testid="cover-picker-dialog"]')!;
    reopenedDialog.querySelector<HTMLButtonElement>('[data-testid="paste-cover-btn"]')!.click();
    await flushPromises();
    expect(mockCtrl.invocations.some((i) => i.cmd === "library_set_cover_clipboard")).toBe(true);

    // 4. 此时可点击「恢复自动识别」清除自定义封面
    reopenedDialog.querySelector<HTMLButtonElement>('[data-testid="clear-cover-btn"]')!.click();
    await flushPromises();
    expect(mockCtrl.invocations.some((i) => i.cmd === "library_clear_cover")).toBe(true);
    wrapper.unmount();
  });

  it("generates unique scope IDs after deletion, enables LibraryOverview scroll, and isolates CoverCropModal pointer/Escape", async () => {
    const pinia = createPinia();
    const wrapper = mount(App, {
      attachTo: document.body,
      global: { plugins: [pinia] },
    });
    await flushPromises();

    // 1. LibraryOverview 根容器必须具备 flex-1 overflow-y-auto，避免游戏增多时底部卡片截断不可滚动
    const overviewSection = wrapper.find("section");
    expect(overviewSection.exists()).toBe(true);
    expect(overviewSection.classes()).toContain("overflow-y-auto");
    expect(overviewSection.classes()).toContain("flex-1");

    // 2. RuleEditorDialog：新建两条 -> 删除第一条 -> 再新增一条 -> 保存时两条 ID 绝不可冲突
    const unruled = structuredClone(makeSampleWorkbench("indie_mystery"));
    unruled.pendingSuggestions = [];
    const defaultGetWb = mockCtrl.handlers.vault_get_workbench;
    mockCtrl.handlers.vault_get_workbench = (args) =>
      args?.gameId === "indie_mystery" ? structuredClone(unruled) : defaultGetWb(args);

    useLibraryStore(pinia).selectGame("indie_mystery");
    await flushPromises();
    await wrapper.find('[data-testid="banner-open-rule-editor-btn"]').trigger("click");
    await flushPromises();

    const dialog = document.body.querySelector('[data-testid="rule-editor-dialog"]')!;
    dialog.querySelector<HTMLButtonElement>('[data-testid="add-file-scope-btn"]')!.click();
    await flushPromises();

    // 删除第 1 条（manual-file-1），保留第 2 条（manual-file-2），再新增一条
    const deleteBtns = Array.from(dialog.querySelectorAll<HTMLButtonElement>("button")).filter((b) =>
      b.textContent?.includes("删除"),
    );
    expect(deleteBtns.length).toBeGreaterThanOrEqual(2);
    deleteBtns[0].click();
    await flushPromises();

    dialog.querySelector<HTMLButtonElement>('[data-testid="add-file-scope-btn"]')!.click();
    await flushPromises();

    const input0 = dialog.querySelector<HTMLInputElement>('[data-testid="rule-file-root-input-0"]')!;
    const input1 = dialog.querySelector<HTMLInputElement>('[data-testid="rule-file-root-input-1"]')!;
    input0.value = "GameSave";
    input0.dispatchEvent(new Event("input"));
    input1.value = "ExtraSave";
    input1.dispatchEvent(new Event("input"));
    await flushPromises();

    dialog.querySelector<HTMLButtonElement>('[data-testid="save-manual-rule-btn"]')!.click();
    await flushPromises();

    const saveCall = mockCtrl.invocations.find((i) => i.cmd === "vault_save_manual_rule");
    const savedScopes = (saveCall?.args?.scopes as Array<{ id: string }>) ?? [];
    expect(savedScopes.length).toBe(2);
    expect(new Set(savedScopes.map((s) => s.id)).size).toBe(2);

    // 3. CoverCropModal 必须自带 pointer-events-auto，且按 Escape 仅取消裁剪器而不穿透外层监听
    useLibraryStore(pinia).selectGame("hollow_knight");
    await flushPromises();
    await wrapper.find('[data-testid="hero-cover-edit-btn"]').trigger("click");
    await flushPromises();

    mockCtrl.emit(APP_EVENTS.COVER_CAPTURE_READY, {
      captureId: "cap-escape-test",
      gameId: "hollow_knight",
      dataUrl:
        "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO7+8l8AAAAASUVORK5CYII=",
      width: 1280,
      height: 720,
    });
    await flushPromises();

    const cropModal = document.body.querySelector('[data-testid="cover-crop-modal"]')!;
    expect(cropModal).toBeTruthy();
    expect(cropModal.className).toContain("pointer-events-auto");

    let outerEscSeen = false;
    const outerListener = (ev: KeyboardEvent) => {
      if (ev.key === "Escape") outerEscSeen = true;
    };
    window.addEventListener("keydown", outerListener);
    window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", cancelable: true }));
    await flushPromises();
    window.removeEventListener("keydown", outerListener);

    expect(document.body.querySelector('[data-testid="cover-crop-modal"]')).toBeNull();
    expect(outerEscSeen).toBe(false);
    wrapper.unmount();
  });

  it("preserves RuleEditorDialog limits and comma filenames, opens ConflictResolveDialog on conflict branch click, and disarms hotkey on CoverPicker close", async () => {
    const customWb = structuredClone(makeSampleWorkbench("hollow_knight"));
    customWb.activeRule = {
      schema_version: 2,
      game_id: "hollow_knight",
      source: "user_manual",
      confidence: 100,
      scopes: [
        {
          kind: "file",
          id: "comma-scope",
          root: "<gameRoot>/saves",
          policy: "explicit_files",
          include: ["save,1.sav", "slot_2.dat"],
          exclude: ["**/*.log"],
          max_file_bytes: 123456,
          max_file_count: 77,
        },
      ],
    };
    const defaultGetWb = mockCtrl.handlers.vault_get_workbench;
    mockCtrl.handlers.vault_get_workbench = (args) =>
      args?.gameId === "hollow_knight" ? structuredClone(customWb) : defaultGetWb(args);

    const pinia = createPinia();
    const wrapper = mount(App, {
      attachTo: document.body,
      global: { plugins: [pinia] },
    });
    await flushPromises();

    // 1. RuleEditorDialog：保留含逗号文件名、max_file_bytes 与 max_file_count
    useLibraryStore(pinia).selectGame("hollow_knight");
    await flushPromises();
    useVaultStore(pinia).ruleEditorOpen = true;
    await flushPromises();

    const ruleDialog = document.body.querySelector('[data-testid="rule-editor-dialog"]')!;
    expect(ruleDialog).toBeTruthy();
    ruleDialog.querySelector<HTMLButtonElement>('[data-testid="save-manual-rule-btn"]')!.click();
    await flushPromises();

    const saveCall = mockCtrl.invocations.find((i) => i.cmd === "vault_save_manual_rule");
    const savedScope = (
      saveCall?.args?.scopes as Array<{
        include?: string[];
        max_file_bytes?: number;
        max_file_count?: number;
      }>
    )[0];
    expect(savedScope.include).toEqual(["save,1.sav", "slot_2.dat"]);
    expect(savedScope.max_file_bytes).toBe(123456);
    expect(savedScope.max_file_count).toBe(77);

    // 2. CoverPickerDialog 关闭时自动取消仍处于待命状态的快捷键截屏
    await wrapper.find('[data-testid="hero-cover-edit-btn"]').trigger("click");
    await flushPromises();
    const coverDialog = document.body.querySelector('[data-testid="cover-picker-dialog"]')!;
    coverDialog.querySelector<HTMLButtonElement>('[data-testid="arm-hotkey-capture-btn"]')!.click();
    await flushPromises();
    expect(useLibraryStore(pinia).armedCapture).not.toBeNull();

    coverDialog.querySelector<HTMLButtonElement>('button[aria-label="关闭"]')!.click();
    await flushPromises();
    expect(useLibraryStore(pinia).armedCapture).toBeNull();
    expect(mockCtrl.invocations.some((i) => i.cmd === "library_discard_cover_capture")).toBe(true);

    // 3. BranchTimelineTab 点击 conflict/* 冲突分支胶囊直接打开冲突裁决，绝不切到冲突分支
    useLibraryStore(pinia).selectGame("elden_ring");
    await flushPromises();
    const conflictPill = wrapper.find('[data-testid="branch-pill-conflict/main-from-deck"]');
    expect(conflictPill.exists()).toBe(true);
    await conflictPill.trigger("click");
    await flushPromises();

    expect(mockCtrl.invocations.some((i) => i.cmd === "vault_switch_branch")).toBe(false);
    expect(mockCtrl.invocations.some((i) => i.cmd === "sync_get_conflict_comparison")).toBe(true);
    expect(document.body.querySelector('[data-testid="conflict-resolve-dialog"]')).toBeTruthy();
    wrapper.unmount();
  });

  it("opens SnapshotContentDrawer to inspect all saved files, sizes, resolved paths and registries inside a snapshot", async () => {
    const pinia = createPinia();
    const wrapper = mount(App, {
      attachTo: document.body,
      global: { plugins: [pinia] },
    });
    await flushPromises();

    useLibraryStore(pinia).selectGame("hollow_knight");
    await flushPromises();

    const inspectBtn = wrapper.find('[data-testid="inspect-snap-snap-hk-002"]');
    expect(inspectBtn.exists()).toBe(true);
    await inspectBtn.trigger("click");
    await flushPromises();

    const drawer = document.body.querySelector('[data-testid="snapshot-content-drawer"]');
    expect(drawer).toBeTruthy();
    expect(drawer!.textContent).toContain("3 个文件");
    expect(drawer!.textContent).toContain("tyranoproject_tyrano_data.sav");
    expect(drawer!.textContent).toContain("tyranoproject_tyrano_quick_save.sav");
    expect(drawer!.textContent).toContain("tyranoproject_sf.sav");
    expect(drawer!.textContent).toContain("<gameRoot>");
    expect(drawer!.textContent).toContain("TeamCherry\\HollowKnight");
    expect(
      mockCtrl.invocations.some(
        (i) => i.cmd === "vault_get_snapshot_detail" && i.args?.snapshotId === "snap-hk-002",
      ),
    ).toBe(true);

    // 抽屉底部可直接跳转到与上一版本的差异对比
    drawer!.querySelector<HTMLButtonElement>('[data-testid="content-drawer-jump-diff"]')!.click();
    await flushPromises();
    expect(document.body.querySelector('[data-testid="snapshot-diff-drawer"]')).toBeTruthy();
    wrapper.unmount();
  });

  it("shows force-stop button during active session and releases running state on click", async () => {
    const pinia = createPinia();
    const wrapper = mount(App, {
      attachTo: document.body,
      global: { plugins: [pinia] },
    });
    await flushPromises();

    useLibraryStore(pinia).selectGame("hollow_knight");
    await flushPromises();

    mockCtrl.emit(APP_EVENTS.SESSION_STARTED, {
      sessionId: "sess-live-1",
      gameId: "hollow_knight",
      pid: 9999,
      mode: "GuardAndAdapt",
    });
    await flushPromises();

    const launchBtn = wrapper.find('[data-testid="launch-game-btn"]');
    expect((launchBtn.element as HTMLButtonElement).disabled).toBe(true);
    expect(launchBtn.text()).toContain("运行守护中");

    const stopBtn = wrapper.find('[data-testid="force-stop-session-btn"]');
    expect(stopBtn.exists()).toBe(true);
    await stopBtn.trigger("click");
    await flushPromises();

    expect(
      mockCtrl.invocations.some(
        (i) => i.cmd === "session_force_stop" && i.args?.gameId === "hollow_knight",
      ),
    ).toBe(true);
    expect(wrapper.find('[data-testid="force-stop-session-btn"]').exists()).toBe(false);
    expect((wrapper.find('[data-testid="launch-game-btn"]').element as HTMLButtonElement).disabled).toBe(
      false,
    );
    wrapper.unmount();
  });
});
