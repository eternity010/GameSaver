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

const dialogOpenMock = vi.fn().mockResolvedValue(null);

vi.mock("@tauri-apps/plugin-dialog", () => ({
  open: (...args: unknown[]) => dialogOpenMock(...args),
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

describe("SyncCenter: Baidu OAuth, Remote Health Check, Reset & Deletion", () => {
  beforeEach(() => {
    mockCtrl.reset();
    document.body.innerHTML = "";
    setActivePinia(createPinia());
  });

  afterEach(() => {
    document.body.innerHTML = "";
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

    await wrapper.find('[data-testid="remote-name-input"]').setValue("我的百度网盘");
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
    await saveBtn!.trigger("click");
    await flushPromises();

    const saveCall = mockCtrl.invocations.find((i) => i.cmd === "sync_save_remote");
    const saveInput = saveCall?.args?.input as {
      e2eEnabled: boolean;
      config: { kind: string; params: Record<string, unknown> };
    };
    expect(saveInput.e2eEnabled).toBe(false);
    expect(saveInput.config.kind).toBe("baidu");
    expect(saveInput.config.params.access_token).toBe("bd-access-token-ok");
    expect(saveInput.config.params.refresh_token).toBe("bd-refresh-token-ok");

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

  it("publishes local catalog, lists cloud games/rules, imports rules and binds remote games to local exe", async () => {
    dialogOpenMock.mockResolvedValueOnce("E:\\LocalGames\\Lifeguard_v1.6\\Game.exe");

    const pinia = createPinia();
    const wrapper = mount(App, {
      attachTo: document.body,
      global: { plugins: [pinia] },
    });
    await flushPromises();

    useLibraryStore(pinia).setView("sync");
    await flushPromises();

    expect(wrapper.find('[data-testid="cloud-catalog-section"]').exists()).toBe(true);

    // 1. 上传本机目录与已识别规则 -> 自动拉取并展示云端目录
    await wrapper.find('[data-testid="publish-catalog-btn"]').trigger("click");
    await flushPromises();
    expect(mockCtrl.invocations.some((i) => i.cmd === "sync_publish_catalog")).toBe(true);
    expect(wrapper.find('[data-testid="remote-catalog-item-dlsite-rj01234567"]').text()).toContain(
      "救生员狂热",
    );
    expect(wrapper.find('[data-testid="remote-catalog-item-indie_mystery"]').text()).toContain(
      "本机已关联",
    );

    // 2. 本机已关联游戏一键导入云端规则
    await wrapper.find('[data-testid="apply-remote-rule-btn-indie_mystery"]').trigger("click");
    await flushPromises();
    const applyCall = mockCtrl.invocations.find(
      (i) => i.cmd === "sync_bind_remote_game" && i.args?.remoteGameId === "indie_mystery",
    );
    expect(applyCall?.args?.localTargetPath).toBeNull();
    expect(applyCall?.args?.applyRule).toBe(true);

    // 3. 本机未注册的冷门云端游戏，选择本机 .exe 直接沿用云端 gameId 绑定并导入规则与存档
    await wrapper.find('[data-testid="bind-exe-btn-dlsite-rj01234567"]').trigger("click");
    await flushPromises();
    const bindCall = mockCtrl.invocations.find(
      (i) => i.cmd === "sync_bind_remote_game" && i.args?.remoteGameId === "dlsite-rj01234567",
    );
    expect(bindCall?.args?.localTargetPath).toBe("E:\\LocalGames\\Lifeguard_v1.6\\Game.exe");
    wrapper.unmount();
  });
});
