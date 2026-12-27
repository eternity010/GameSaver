import { flushPromises, mount } from "@vue/test-utils";
import { createPinia, setActivePinia } from "pinia";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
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

describe("Local Game Body Update Dialog & Cloud Version Label Linkage", () => {
  beforeEach(() => {
    mockCtrl.reset();
    localStorage.clear();
    document.body.innerHTML = "";
    setActivePinia(createPinia());
  });

  afterEach(() => {
    document.body.innerHTML = "";
  });

  it("previews full/patch updates, enforces identity mismatch confirmation, renames game, and auto-uploads labeled cloud body", async () => {
    let currentName = "刮出吧！子宫迷宫ver1.1";
    mockCtrl.handlers.library_list_games = () => [
      {
        gameId: "suzurabyrinth-1bb8b224",
        displayName: currentName,
        installRoot: "E:\\GAMEsaver2games\\suzurabyrinth-1bb8b224",
        executableRel: "SuzuRabyrinth.exe",
        platformSource: "managed_body",
        platformAppId: null,
        activeBranch: "main",
        headSnapshotId: "snap-suzu-1",
        hasActiveRule: true,
        localBodyPresent: true,
        pendingSuggestionCount: 0,
        hasConflictBranch: false,
        updatedAt: 1735006000,
      },
    ];
    mockCtrl.handlers.vault_get_workbench = () => {
      const wb = structuredClone(makeSampleWorkbench("indie_mystery"));
      wb.game.game_id = "suzurabyrinth-1bb8b224";
      wb.game.display_name = currentName;
      wb.game.platform_source = "managed_body";
      wb.game.install_root = "E:\\GAMEsaver2games\\suzurabyrinth-1bb8b224";
      wb.game.executable_rel = "SuzuRabyrinth.exe";
      wb.localBodyPresent = true;
      return wb;
    };
    const sampleCards = [
      {
        gameId: "suzurabyrinth-1bb8b224",
        displayName: currentName,
        executableRel: "SuzuRabyrinth.exe",
        latestVersionId: "v-1735006000",
        latestArchiveBytes: 210_000_000,
        latestTotalRawBytes: 512_000_000,
        latestFileCount: 120,
        latestCreatedAt: 1735006000,
        versionCount: 1,
        versions: [
          {
            format_version: 1,
            game_id: "suzurabyrinth-1bb8b224",
            version_id: "v-1735006000",
            version_label: "v1.1 初版",
            display_name: currentName,
            executable_rel: "SuzuRabyrinth.exe",
            file_count: 120,
            total_raw_bytes: 512_000_000,
            archive_bytes: 210_000_000,
            archive_blake3: "deadbeef",
            excluded_patterns: [],
            created_at: 1735006000,
          },
        ],
        inLocalLibrary: true,
        localBodyPresent: true,
        localInstallRoot: "E:\\GAMEsaver2games\\suzurabyrinth-1bb8b224",
        cover: null,
      },
    ];
    mockCtrl.handlers.body_ext_get_cached_store = () => sampleCards;
    mockCtrl.handlers.body_ext_list_store = () => sampleCards;
    mockCtrl.handlers.sync_hydrate_cloud_library = () => ({
      remoteId: "remote-1",
      totalCloudGames: 1,
      newlyRegistered: 0,
      steamAutoMatched: 0,
      rulesImported: 0,
      coversQueued: 0,
      bodyGamesCount: 1,
      totalCloudBodyBytes: 210_000_000,
      storeCards: sampleCards,
    });
    mockCtrl.handlers.library_preview_body_update = (args) => {
      const mode = (args?.modeOverride as "full_replace" | "overlay_patch" | null) ?? "full_replace";
      return {
        gameId: "suzurabyrinth-1bb8b224",
        sourceInput: String(args?.sourcePath ?? ""),
        resolvedSourceDir: String(args?.sourcePath ?? ""),
        unwrappedNestedDir: false,
        recommendedMode: "full_replace",
        selectedMode: mode,
        targetDir: "E:\\GAMEsaver2games\\suzurabyrinth-1bb8b224",
        localBodyPresent: true,
        currentExecutableRel: "SuzuRabyrinth.exe",
        detectedExecutableRel: mode === "full_replace" ? "SuzuRabyrinth_v12.exe" : "SuzuRabyrinth.exe",
        executableChanged: mode === "full_replace",
        identityWarning:
          mode === "full_replace"
            ? "新版启动程序路径与旧版不同：SuzuRabyrinth.exe → SuzuRabyrinth_v12.exe"
            : null,
        patchAlignmentWarning:
          mode === "overlay_patch"
            ? "补丁目录中的 6 个文件与当前游戏目录均无同名重合（覆盖 0 个旧文件）"
            : null,
        sourceFileCount: mode === "overlay_patch" ? 18 : 260,
        sourceTotalBytes: mode === "overlay_patch" ? 24_000_000 : 520_000_000,
        skippedSaveFiles: 1,
        overwriteFileCount: mode === "overlay_patch" ? 12 : 0,
        addedFileCount: mode === "overlay_patch" ? 6 : 0,
        newPortableSaveScopes: [],
        requiredDiskBytes: 650_000_000,
        diskSpaceOk: true,
        diskSpaceError: null,
        canApply: true,
        blockingReason: null,
      };
    };
    mockCtrl.handlers.library_apply_body_update = (args) => {
      const req = args?.request as { newDisplayName?: string | null; mode: "full_replace" | "overlay_patch" };
      if (req.newDisplayName) currentName = req.newDisplayName;
      return {
        gameId: "suzurabyrinth-1bb8b224",
        mode: req.mode,
        targetDir: "E:\\GAMEsaver2games\\suzurabyrinth-1bb8b224",
        executableRel: "SuzuRabyrinth_v12.exe",
        displayName: currentName,
        copiedFiles: 260,
        overwrittenFiles: 0,
        addedFiles: 260,
        skippedSaveFiles: 1,
        totalBytesWritten: 520_000_000,
        safetySnapshotId: "snap-pre-update-1",
        savesRestored: true,
        mergedPortableScopes: [],
      };
    };

    const pinia = createPinia();
    const wrapper = mount(App, {
      attachTo: document.body,
      global: { plugins: [pinia] },
    });
    await flushPromises();

    useLibraryStore(pinia).selectGame("suzurabyrinth-1bb8b224");
    await flushPromises();

    // 切到「启动与环境」，校验既有云端版本标签 pill 展示
    const envTab = wrapper.findAll("button").find((b) => b.text().includes("启动与环境"));
    envTab!.element.dispatchEvent(new MouseEvent("mousedown", { bubbles: true, button: 0 }));
    await envTab!.trigger("click");
    await flushPromises();
    expect(wrapper.find('[data-testid="cloud-version-label-v-1735006000"]').text()).toContain("v1.1 初版");

    // 点击「打开游戏目录」调用后端打开本地文件夹
    await wrapper.find('[data-testid="env-open-install-dir-btn"]').trigger("click");
    await flushPromises();
    expect(mockCtrl.invocations.find((i) => i.cmd === "library_open_install_dir")?.args).toEqual({
      gameId: "suzurabyrinth-1bb8b224",
    });

    // 打开「更新本体 / 打补丁」弹窗
    await wrapper.find('[data-testid="open-update-body-btn"]').trigger("click");
    await flushPromises();
    const dialog = document.body.querySelector('[data-testid="update-body-dialog"]');
    expect(dialog).toBeTruthy();

    // 输入新版源路径并预检
    const pathInput = dialog!.querySelector<HTMLInputElement>('[data-testid="update-source-path-input"]')!;
    pathInput.value = "F:\\Butter\\SuzuRabyrinth_v1.2";
    pathInput.dispatchEvent(new Event("input"));
    await flushPromises();
    dialog!.querySelector<HTMLButtonElement>('[data-testid="update-preview-btn"]')!.click();
    await flushPromises();

    // 启动程序变更告警出现，且未勾选确认前应用按钮不可点
    expect(dialog!.querySelector('[data-testid="update-identity-warning"]')).toBeTruthy();
    const applyBtn = dialog!.querySelector<HTMLButtonElement>('[data-testid="update-apply-btn"]')!;
    expect(applyBtn.disabled).toBe(true);

    // 切换一次补丁模式再切回完整替换，验证模式切换重新调用预检与补丁层级错位提醒
    dialog!.querySelector<HTMLButtonElement>('[data-testid="update-mode-overlay_patch"]')!.click();
    await flushPromises();
    expect(
      mockCtrl.invocations.some(
        (i) => i.cmd === "library_preview_body_update" && i.args?.modeOverride === "overlay_patch",
      ),
    ).toBe(true);
    expect(dialog!.querySelector('[data-testid="update-patch-alignment-warning"]')).toBeTruthy();
    dialog!.querySelector<HTMLButtonElement>('[data-testid="update-mode-full_replace"]')!.click();
    await flushPromises();

    // 勾选确认、顺手改名、勾选自动上传云端并填写版本标签
    const confirmBox = dialog!.querySelector<HTMLInputElement>(
      '[data-testid="update-confirm-mismatch-checkbox"]',
    )!;
    confirmBox.checked = true;
    confirmBox.dispatchEvent(new Event("change"));
    const nameInput = dialog!.querySelector<HTMLInputElement>(
      '[data-testid="update-new-display-name-input"]',
    )!;
    nameInput.value = "刮出吧！子宫迷宫ver1.2";
    nameInput.dispatchEvent(new Event("input"));
    const autoUpBox = dialog!.querySelector<HTMLInputElement>(
      '[data-testid="update-auto-upload-checkbox"]',
    )!;
    autoUpBox.checked = true;
    autoUpBox.dispatchEvent(new Event("change"));
    await flushPromises();
    const labelInput = dialog!.querySelector<HTMLInputElement>(
      '[data-testid="update-version-label-input"]',
    )!;
    labelInput.value = "v1.2 含汉化";
    labelInput.dispatchEvent(new Event("input"));
    await flushPromises();

    expect(applyBtn.disabled).toBe(false);
    applyBtn.click();
    await flushPromises();

    // 验证后端更新与自动上传（含版本标签）都被准确调用
    const applyCall = mockCtrl.invocations.find((i) => i.cmd === "library_apply_body_update");
    expect(applyCall?.args).toEqual({
      gameId: "suzurabyrinth-1bb8b224",
      request: {
        sourcePath: "F:\\Butter\\SuzuRabyrinth_v1.2",
        mode: "full_replace",
        newDisplayName: "刮出吧！子宫迷宫ver1.2",
        confirmIdentityMismatch: true,
      },
    });
    const uploadCall = mockCtrl.invocations.find((i) => i.cmd === "body_ext_package_game");
    expect(uploadCall?.args).toEqual({
      remoteId: "remote-1",
      gameId: "suzurabyrinth-1bb8b224",
      versionLabel: "v1.2 含汉化",
    });
    wrapper.unmount();
  });
});
