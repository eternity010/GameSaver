import { afterEach, beforeEach, vi } from "vitest";
import { clearCloudGameCoverCache } from "../api";
import { resetViewCachesForTest } from "../cacheControl";
import { resetTaskFeedForTest } from "../taskFeed";
import { resetToastsForTest } from "../toast";
import { tauriMock } from "./tauriMock";

vi.mock("@tauri-apps/api/core", () => ({
  invoke: <T = unknown>(command: string, args?: Record<string, unknown>) =>
    tauriMock.invoke<T>(command, args),
}));

vi.mock("@tauri-apps/api/event", () => ({
  listen: (eventName: string, handler: (event: { event: string; payload: unknown }) => void) =>
    tauriMock.listen(eventName, handler),
}));

vi.mock("@tauri-apps/plugin-dialog", () => ({
  confirm: (message: string, title?: string) => tauriMock.confirm(message, title),
  open: (options?: Record<string, unknown>) => tauriMock.openDialog(options),
}));

vi.mock("@tauri-apps/api/webview", () => ({
  getCurrentWebview: () => ({
    onDragDropEvent: (
      handler: (event: { payload: { type: "enter" | "over" | "drop" | "leave"; paths?: string[] } }) => void,
    ) => tauriMock.onDragDropEvent(handler),
  }),
}));

vi.mock("@tauri-apps/api/window", () => ({
  getCurrentWindow: () => ({
    minimize: () => tauriMock.minimizeWindow(),
  }),
}));

function resetFrontendState(): void {
  resetTaskFeedForTest();
  resetViewCachesForTest();
  resetToastsForTest();
  clearCloudGameCoverCache();
  if (typeof localStorage !== "undefined") {
    localStorage.clear();
  }
  tauriMock.reset();
}

beforeEach(() => {
  resetFrontendState();
});

afterEach(() => {
  resetFrontendState();
});
