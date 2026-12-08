import { mount } from "@vue/test-utils";
import { describe, expect, it } from "vitest";
import PlatformSettings from "./PlatformSettings.vue";
import {
  flushUi,
  makeBaiduConfig,
  makeBaiduStatus,
  makeTask,
  setupAppBackendMock,
} from "../test/fixtures";
import { tauriMock } from "../test/tauriMock";
import type { CloudAccountStatus, LibrarySettings } from "../api";

function findButtonByText(root: ParentNode, text: string): HTMLButtonElement | undefined {
  return Array.from(root.querySelectorAll("button")).find((btn) =>
    btn.textContent?.includes(text),
  ) as HTMLButtonElement | undefined;
}

function makeLibrarySettings(overrides: Partial<LibrarySettings> = {}): LibrarySettings {
  return {
    libraryRoot: "E:\\GameSaver",
    gamesPath: "E:\\GameSaver\\games",
    bodyPackagesPath: "E:\\GameSaver\\body-packages",
    savesPath: "E:\\GameSaver\\saves",
    gamesBytes: 4 * 1024 * 1024 * 1024,
    bodyPackagesBytes: 512 * 1024 * 1024,
    savesBytes: 64 * 1024 * 1024,
    coversBytes: 2 * 1024 * 1024,
    totalBytes: 4.56 * 1024 * 1024 * 1024,
    fileCount: 320,
    freeBytes: 120 * 1024 * 1024 * 1024,
    pendingMigrationSource: null,
    migrationWarning: null,
    ...overrides,
  };
}

function makeCloudAccountStatus(
  overrides: Partial<CloudAccountStatus> = {},
): CloudAccountStatus {
  return {
    profileAvailable: true,
    remoteSize: 4096,
    remoteUpdatedAt: 1700000800,
    ...overrides,
  };
}

describe("PlatformSettings component robustness", () => {
  it("renders library storage settings, blocks root change while migration is pending, and resumes migration cleanly", async () => {
    let currentLibrary = makeLibrarySettings({
      pendingMigrationSource: "D:\\OldGameSaver",
      migrationWarning: "新游戏库已启用，旧目录尚未清理完成：D:\\OldGameSaver",
    });

    const backend = setupAppBackendMock(
      {},
      {
        get_library_settings: () => ({ ...currentLibrary }),
        get_baidu_quota: () => ({
          total: 2048 * 1024 * 1024 * 1024,
          used: 512 * 1024 * 1024 * 1024,
          free: 1536 * 1024 * 1024 * 1024,
          expire: false,
        }),
        get_cloud_account_status: () => makeCloudAccountStatus(),
        resume_library_migration_task: () => {
          backend.tasks = [
            makeTask({
              taskId: "task-resume-mig",
              taskType: "resume_library_migration",
              status: "running",
              progress: 55,
              message: "正在清理旧目录",
            }),
          ];
          return "task-resume-mig";
        },
        start_set_library_root_task: () => {
          backend.tasks = [
            makeTask({
              taskId: "task-set-root",
              taskType: "set_library_root",
              status: "running",
              progress: 20,
              message: "正在迁移游戏库",
            }),
          ];
          return "task-set-root";
        },
      },
    );

    const wrapper = mount(PlatformSettings);
    await flushUi(8);

    // 1. Pending migration disables "更换位置" and shows resume warning + action button
    expect(wrapper.text()).toContain("E:\\GameSaver");
    expect(wrapper.text()).toContain("新游戏库已启用，旧目录尚未清理完成");
    const changeRootBtn = findButtonByText(wrapper.element, "更换位置")!;
    expect(changeRootBtn.disabled).toBe(true);

    // Emit storage event when clicking storage overview button
    findButtonByText(wrapper.element, "查看各游戏存储占用")!.click();
    await flushUi(2);
    expect(wrapper.emitted("storage")).toHaveLength(1);

    // 2. Click "继续迁移 / 重试清理" -> invokes resume_library_migration_task and tracks task progress
    findButtonByText(wrapper.element, "继续迁移 / 重试清理")!.click();
    await flushUi(8);
    expect(tauriMock.invocationsOf("resume_library_migration_task")).toHaveLength(1);
    expect(wrapper.text()).toContain("正在清理旧目录");

    // 3. Complete migration task -> warning clears and "更换位置" unlocks
    currentLibrary = makeLibrarySettings();
    backend.tasks = [
      makeTask({
        taskId: "task-resume-mig",
        taskType: "resume_library_migration",
        status: "success",
        progress: 100,
        message: "游戏库迁移处理已完成",
      }),
    ];
    await tauriMock.emit("task-changed", { taskId: "task-resume-mig" });
    await new Promise((resolve) => setTimeout(resolve, 220));
    await flushUi(10);

    expect(wrapper.text()).toContain("游戏库迁移处理已完成");
    expect(findButtonByText(wrapper.element, "更换位置")!.disabled).toBe(false);

    // 4. Choosing a new root folder starts set_library_root task
    tauriMock.setOpenDialogHandler(() => "F:\\NewGameSaver");
    findButtonByText(wrapper.element, "更换位置")!.click();
    await flushUi(8);
    expect(tauriMock.invocationsOf("start_set_library_root_task")[0].args).toEqual({
      targetRoot: "F:\\NewGameSaver",
    });

    wrapper.unmount();
  });

  it("saves Baidu credentials, toggles auto-upload and save-sync settings, and updates cloud keep limit", async () => {
    const backend = setupAppBackendMock(
      {
        baiduConfig: makeBaiduConfig({
          appKey: "old-key",
          autoUploadBody: false,
          autoSyncSave: true,
          checkCloudSaveOnLaunch: true,
          cloudSaveKeepLimit: 10,
        }),
        baiduStatus: makeBaiduStatus({ authorized: true }),
      },
      {
        get_library_settings: () => makeLibrarySettings(),
        get_baidu_quota: () => ({
          total: 1024 * 1024 * 1024,
          used: 256 * 1024 * 1024,
          free: 768 * 1024 * 1024,
          expire: false,
        }),
        get_cloud_account_status: () => makeCloudAccountStatus(),
        save_baidu_config: (args) => {
          backend.baiduConfig = {
            ...backend.baiduConfig,
            configured: true,
            appKey: String(args?.appKey ?? ""),
            secretKeyConfigured: true,
          };
          backend.baiduStatus = makeBaiduStatus({ authorized: false });
          return { ...backend.baiduConfig };
        },
        set_baidu_auto_upload: (args) => {
          backend.baiduConfig = {
            ...backend.baiduConfig,
            autoUploadBody: Boolean(args?.enabled),
          };
          return { ...backend.baiduConfig };
        },
        update_baidu_save_sync_settings: (args) => {
          backend.baiduConfig = {
            ...backend.baiduConfig,
            autoSyncSave: Boolean(args?.autoSyncSave),
            checkCloudSaveOnLaunch: Boolean(args?.checkCloudSaveOnLaunch),
            cloudSaveKeepLimit: Number(args?.cloudSaveKeepLimit ?? 10),
          };
          return { ...backend.baiduConfig };
        },
      },
    );

    const wrapper = mount(PlatformSettings);
    await flushUi(8);

    // Switch to Baidu section
    findButtonByText(wrapper.element, "网盘与同步")!.click();
    await flushUi(4);

    // Save button disabled while secretKey is empty
    const saveBtn = findButtonByText(wrapper.element, "保存凭证")!;
    expect(saveBtn.disabled).toBe(true);

    const inputs = wrapper.findAll("input");
    await inputs[0].setValue("new-app-key");
    await inputs[1].setValue("new-secret-key");
    await flushUi(2);
    expect(saveBtn.disabled).toBe(false);

    saveBtn.click();
    await flushUi(8);
    expect(tauriMock.invocationsOf("save_baidu_config")[0].args).toEqual({
      appKey: "new-app-key",
      secretKey: "new-secret-key",
    });
    expect(wrapper.text()).toContain("请重新完成百度授权");

    // Toggle auto-upload body
    findButtonByText(wrapper.element, "自动上传游戏本体")!.click();
    await flushUi(6);
    expect(tauriMock.invocationsOf("set_baidu_auto_upload")[0].args).toEqual({ enabled: true });
    expect(wrapper.text()).toContain("自动上传已开启");

    // Toggle auto-sync save and change cloud keep limit
    findButtonByText(wrapper.element, "游戏退出后自动同步存档")!.click();
    await flushUi(6);
    expect(tauriMock.invocationsOf("update_baidu_save_sync_settings")[0].args).toEqual({
      autoSyncSave: false,
      checkCloudSaveOnLaunch: true,
      cloudSaveKeepLimit: 10,
    });

    await wrapper.find("select").setValue("20");
    await flushUi(6);
    expect(tauriMock.invocationsOf("update_baidu_save_sync_settings")[1].args).toEqual({
      autoSyncSave: false,
      checkCloudSaveOnLaunch: true,
      cloudSaveKeepLimit: 20,
    });

    wrapper.unmount();
  });

  it("drives OOB authorization URL generation, browser launch fallback error, and code exchange with quota display", async () => {
    const backend = setupAppBackendMock(
      {
        baiduConfig: makeBaiduConfig({ configured: true }),
        baiduStatus: makeBaiduStatus({ authorized: false }),
      },
      {
        get_library_settings: () => makeLibrarySettings(),
        get_baidu_quota: () => ({
          total: 200 * 1024 * 1024 * 1024,
          used: 50 * 1024 * 1024 * 1024,
          free: 150 * 1024 * 1024 * 1024,
          expire: false,
        }),
        get_cloud_account_status: () => makeCloudAccountStatus(),
        build_baidu_authorize_url: () => "https://openapi.baidu.com/oauth/2.0/authorize?mock=1",
        open_baidu_authorize_page: () => {
          throw new Error("未找到默认浏览器");
        },
        exchange_baidu_code: () => {
          backend.baiduStatus = makeBaiduStatus({ authorized: true });
          return null;
        },
      },
    );

    const wrapper = mount(PlatformSettings);
    await flushUi(8);

    findButtonByText(wrapper.element, "授权与空间")!.click();
    await flushUi(4);

    // Generate URL
    findButtonByText(wrapper.element, "生成授权页面")!.click();
    await flushUi(6);
    expect(tauriMock.invocationsOf("build_baidu_authorize_url")).toHaveLength(1);
    expect(wrapper.find('input[readonly]').element).toBeTruthy();

    // Opening browser fails gracefully with visible alert
    findButtonByText(wrapper.element, "打开百度授权页面")!.click();
    await flushUi(6);
    expect(wrapper.text()).toContain("未找到默认浏览器");

    // Exchange code -> authorizes and loads quota bar (25%)
    const codeInput = wrapper.find('input[placeholder*="Code"]');
    await codeInput.setValue("oob-code-123");
    await flushUi(2);
    findButtonByText(wrapper.element, "完成授权")!.click();
    await flushUi(10);

    expect(tauriMock.invocationsOf("exchange_baidu_code")[0].args).toEqual({
      code: "oob-code-123",
    });
    expect(wrapper.text()).toContain("25%");
    expect(wrapper.text()).toContain("已连接");

    wrapper.unmount();
  });

  it("guards cloud account restore with confirmAction and surfaces failed task errors", async () => {
    const backend = setupAppBackendMock(
      {
        baiduConfig: makeBaiduConfig({ configured: true }),
        baiduStatus: makeBaiduStatus({ authorized: true }),
      },
      {
        get_library_settings: () => makeLibrarySettings(),
        get_baidu_quota: () => ({
          total: 1024 * 1024 * 1024,
          used: 100 * 1024 * 1024,
          free: 924 * 1024 * 1024,
          expire: false,
        }),
        get_cloud_account_status: () => makeCloudAccountStatus({ profileAvailable: true }),
        start_download_cloud_account_task: () => {
          backend.tasks = [
            makeTask({
              taskId: "task-acc-restore",
              taskType: "restore_cloud_account",
              status: "failed",
              progress: 100,
              message: "恢复云端档案失败",
              error: "游戏正在运行，请先关闭游戏",
            }),
          ];
          return "task-acc-restore";
        },
        start_upload_cloud_account_task: () => {
          backend.tasks = [
            makeTask({
              taskId: "task-acc-upload",
              taskType: "cloud_account_sync",
              status: "success",
              progress: 100,
              message: "云端档案上传完成",
            }),
          ];
          return "task-acc-upload";
        },
      },
    );

    const wrapper = mount(PlatformSettings);
    await flushUi(8);

    findButtonByText(wrapper.element, "云端档案")!.click();
    await flushUi(4);
    expect(wrapper.text()).toContain("已有云端档案");

    // 1. Cancel restore confirm -> ZERO calls
    tauriMock.setConfirmHandler(() => false);
    findButtonByText(wrapper.element, "从云端恢复")!.click();
    await flushUi(4);
    expect(tauriMock.invocationsOf("start_download_cloud_account_task")).toHaveLength(0);

    // 2. Confirm restore -> backend task fails -> displays error banner
    tauriMock.setConfirmHandler(() => true);
    findButtonByText(wrapper.element, "从云端恢复")!.click();
    await flushUi(10);
    expect(tauriMock.invocationsOf("start_download_cloud_account_task")).toHaveLength(1);
    expect(wrapper.find(".settings-alert-error").text()).toContain("游戏正在运行");

    // 3. Upload local archive succeeds
    findButtonByText(wrapper.element, "上传本机档案")!.click();
    await flushUi(10);
    expect(tauriMock.invocationsOf("start_upload_cloud_account_task")).toHaveLength(1);
    expect(wrapper.find(".settings-alert-success").text()).toContain("云端档案上传完成");

    wrapper.unmount();
  });
});
