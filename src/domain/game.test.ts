import { describe, expect, it } from "vitest";
import {
  createDefaultSaveScope,
  DEFAULT_EXCLUDE_DIRECTORIES,
  DEFAULT_EXCLUDE_PATTERNS,
  gameStatusLabel,
  needsStoreUpload,
  type Game,
} from "./game";

function makeGame(overrides: Partial<Game> = {}): Game {
  return {
    gameUid: "game-1",
    gameKey: "demo-game",
    displayName: "Demo Game",
    managedPath: "E:\\Games\\game-1",
    lifecycle: "active",
    health: "ready",
    cloudStatus: "local_only",
    launch: {
      executableRelativePath: "Game.exe",
      arguments: [],
    },
    ...overrides,
  };
}

describe("domain/game", () => {
  it("computes gameStatusLabel across lifecycle and health states", () => {
    expect(gameStatusLabel(makeGame())).toBe("可启动");
    expect(gameStatusLabel(makeGame({ lifecycle: "pending_setup", health: "needs_setup" }))).toBe("需要设置");
    expect(gameStatusLabel(makeGame({ lifecycle: "needs_repair", health: "ready" }))).toBe("需要处理");
    expect(gameStatusLabel(makeGame({ health: "broken" }))).toBe("需要处理");
    expect(gameStatusLabel(makeGame({ health: "needs_attention" }))).toBe("需要处理");
  });

  it("computes needsStoreUpload only for healthy active games with pending upload reminder", () => {
    expect(needsStoreUpload(makeGame())).toBe(false);
    expect(
      needsStoreUpload(makeGame({ pendingBodyUpload: { packageVersionIds: ["v1"] } })),
    ).toBe(true);
    expect(
      needsStoreUpload(makeGame({ lifecycle: "pending_setup", pendingBodyUpload: { packageVersionIds: ["v1"] } })),
    ).toBe(false);
    expect(
      needsStoreUpload(makeGame({ health: "broken", pendingBodyUpload: { packageVersionIds: ["v1"] } })),
    ).toBe(false);
  });

  it("createDefaultSaveScope returns isolated exclusion arrays and expected defaults", () => {
    const scope = createDefaultSaveScope("C:\\Saves\\Demo", "local_low");
    expect(scope.rootType).toBe("local_low");
    expect(scope.rootPath).toBe("C:\\Saves\\Demo");
    expect(scope.includeDirectories).toEqual(["."]);
    expect(scope.unknownFilePolicy).toBe("protect");
    expect(scope.maxFileBytes).toBe(10 * 1024 * 1024);
    expect(scope.excludeDirectories).toContain("analytics");

    scope.excludePatterns.push("*.custom");
    scope.excludeDirectories.push("temp_extra");
    expect(DEFAULT_EXCLUDE_PATTERNS).not.toContain("*.custom");
    expect(DEFAULT_EXCLUDE_DIRECTORIES).not.toContain("temp_extra");
  });
});
