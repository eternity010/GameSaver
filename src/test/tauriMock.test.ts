import { describe, expect, it } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { confirm, open } from "@tauri-apps/plugin-dialog";
import { tauriMock } from "./tauriMock";

describe("tauriMock harness", () => {
  it("routes invoke, events, dialogs, drag-drop, and window APIs through a single resettable mock", async () => {
    tauriMock
      .onInvoke("list_games", () => [{ gameUid: "g1" }])
      .setConfirmResult(false)
      .setOpenDialogResult("D:\\Games\\Sample");

    const games = await invoke<Array<{ gameUid: string }>>("list_games");
    expect(games).toEqual([{ gameUid: "g1" }]);
    expect(tauriMock.invocationsOf("list_games")).toHaveLength(1);

    const received: unknown[] = [];
    const unlisten = await listen("task-changed", (event) => received.push(event.payload));
    tauriMock.emit("task-changed", { taskId: "t1", kind: "finished" });
    expect(received).toEqual([{ taskId: "t1", kind: "finished" }]);
    unlisten();
    expect(tauriMock.listenerCount("task-changed")).toBe(0);

    const dropped: string[][] = [];
    const unlistenDrop = await getCurrentWebview().onDragDropEvent((event) => {
      if (event.payload.type === "drop") dropped.push(event.payload.paths ?? []);
    });
    tauriMock.emitDragDrop({ type: "drop", paths: ["D:\\Games\\Sample"] });
    expect(dropped).toEqual([["D:\\Games\\Sample"]]);
    unlistenDrop();

    expect(await confirm("确认继续？")).toBe(false);
    expect(await open({ directory: true })).toBe("D:\\Games\\Sample");

    await getCurrentWindow().minimize();
    expect(tauriMock.windowMinimizeCount).toBe(1);
  });

  it("rejects unmocked commands explicitly except report_frontend_error", async () => {
    await expect(invoke("report_frontend_error", { error: { source: "test", message: "ok" } })).resolves.toBeUndefined();
    await expect(invoke("unknown_command")).rejects.toThrow("Unmocked Tauri command: unknown_command");
  });
});
