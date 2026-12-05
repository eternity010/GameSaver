const fs = require("node:fs");
const path = require("node:path");
const assert = require("node:assert/strict");
const { createRequire } = require("node:module");

const root = path.resolve(process.argv[2] || path.join(__dirname, ".."));
const projectRequire = createRequire(path.join(process.argv[3] || root, "package.json"));
const ts = projectRequire("typescript");
const vue = projectRequire("vue");
const passed = [];

function deferred() {
  let resolve;
  let reject;
  const promise = new Promise((accept, decline) => { resolve = accept; reject = decline; });
  return { promise, resolve, reject };
}

function clock() {
  let nextId = 0;
  const timers = new Map();
  return {
    setTimeout(callback, delay) { timers.set(++nextId, { callback, delay }); return nextId; },
    clearTimeout(timer) { timers.delete(timer); },
    fire(delay) {
      for (const [timer, entry] of [...timers]) {
        if (entry.delay === delay) { timers.delete(timer); entry.callback(); }
      }
    },
    delays() { return [...timers.values()].map(entry => entry.delay); },
  };
}

const emptyPage = { games: [], page: 1, totalCount: 0, totalPages: 1, hasMore: false };
const gameA = { gameUid: "game-a", gameKey: "key-a", displayName: "Game A", lifecycle: "active", health: "ready", executableRelativePath: "game.exe" };
const gameB = { ...gameA, gameUid: "game-b", gameKey: "key-b", displayName: "Game B" };
const version = { versionId: "v1", path: "/v1.zip", size: 10, fsId: 1 };

function load(relative, exposed, replacements = {}) {
  const source = fs.readFileSync(path.join(root, relative), "utf8");
  const original = relative.endsWith(".vue") ? source.match(/<script setup lang="ts">([\s\S]*?)<\/script>/)[1] : source;
  const parsed = ts.createSourceFile(relative, original, ts.ScriptTarget.Latest, true, ts.ScriptKind.TS);
  let script = original;
  for (const statement of [...parsed.statements].reverse()) {
    if (ts.isImportDeclaration(statement)) script = script.slice(0, statement.getFullStart()) + script.slice(statement.end);
  }
  const timer = clock();
  const unmount = [];
  const feed = { tasks: vue.ref([]), loading: vue.ref(false), error: vue.ref(""), refresh: async () => {}, release() {} };
  const context = {
    ref: vue.ref, computed: vue.computed, watch: vue.watch, nextTick: vue.nextTick,
    onMounted() {}, onUnmounted: callback => unmount.push(callback),
    defineProps: () => ({ game: gameA }), defineEmits: () => () => {},
    useTaskFeed: () => feed, listen: async () => () => {},
    ...(relative.endsWith(".vue") ? {
      useToasts: () => ({ toasts: vue.ref([]), showToast() {}, dismissToast() {} }),
      showToast() {},
      dismissToast() {},
      invalidateLocalStorageCaches() {},
      invalidateCloudCaches() {},
      getCachedCloudSaveOverview: () => null,
      rememberCloudSaveOverview() {},
      getStorageCacheEpoch: () => 0,
      getCloudCacheEpoch: () => 0,
      getBaiduConfig: async () => ({ checkCloudSaveOnLaunch: false }),
      getBaiduStatus: async () => ({ authorized: false }),
      getCloudSaveOverview: async () => ({ status: { syncState: "synced" }, versions: [] }),
      subscribeTaskChanged: () => () => {},
      inspectAddGameSource: async (inputPath) => ({
        sourcePath: inputPath,
        suggestedDisplayName: String(inputPath).split(/[\\/]/).filter(Boolean).pop() || "",
        selectedExecutable: null,
        candidates: [],
      }),
      getCurrentWebview: () => ({ onDragDropEvent: async () => () => {} }),
    } : {}),
    openPathInExplorer: async () => {},
    renameGame: async (_, displayName) => ({ ...gameA, displayName }),
    taskPolicyOf: () => ({ badge: true }), gameStatusLabel: game => game.health === "ready" ? "可启动" : "需要处理",
    localStorage: { getItem: () => null, setItem() {} },
    setTimeout: timer.setTimeout, clearTimeout: timer.clearTimeout,
    listCloudGames: async () => emptyPage, getCachedCloudGames: async () => null, clearCloudGameCoverCache() {}, listGames: async () => [], getGameCoverUrl: () => "",
    document: { querySelector: () => null }, window: { innerWidth: 1280, innerHeight: 800, addEventListener() {}, removeEventListener() {} }, console,
    ...replacements,
  };
  const compiled = ts.transpileModule(`${script}\nexports.probe = { ${exposed.join(", ")} };`, {
    fileName: relative.replace(/\.vue$/, ".ts"), reportDiagnostics: true,
    compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.CommonJS },
  });
  assert.equal(compiled.diagnostics.filter(entry => entry.category === ts.DiagnosticCategory.Error).length, 0);
  const exports = {};
  const scope = vue.effectScope();
  scope.run(() => new Function("exports", ...Object.keys(context), compiled.outputText)(exports, ...Object.values(context)));
  return { ...exports.probe, clock: timer, dispose() { for (const callback of unmount) callback(); scope.stop(); } };
}

async function flush() {
  for (let turn = 0; turn < 12; turn++) { await Promise.resolve(); await vue.nextTick(); }
}

async function check(name, run) {
  try { await run(); passed.push(name); }
  catch (error) { error.message = `${name}: ${error.message}`; throw error; }
}

const appFields = ["activePage", "games", "cloudInstallUid", "cloudOperationTaskId", "cloudInstallProgress", "cloudInstallMessage", "cloudInstallNotice", "cloudInstallError", "cloudFeedbackGameKey", "beginCloudOperation", "endCloudOperation", "watchCloudInstall", "watchCloudDeletion", "deleteCloudVersion", "installAndLaunch"];

async function taskFeedChecks() {
  await check("task refresh drains changes received during a request", async () => {
    const requests = [];
    let changed;
    const feed = load("src/taskFeed.ts", ["useTaskFeed", "tasks"], {
      listTasks: () => { const request = deferred(); requests.push(request); return request.promise; },
      listen: async (_, callback) => { changed = callback; return () => {}; },
    });
    const subscription = feed.useTaskFeed();
    await flush();
    changed(); feed.clock.fire(80);
    const refreshed = subscription.refresh();
    requests[0].resolve([{ taskId: "deleted-task", status: "success" }]);
    await flush();
    assert.equal(requests.length, 2);
    assert.equal(feed.tasks.value.length, 0);
    requests[1].resolve([]);
    await refreshed;
    assert.equal(feed.tasks.value.length, 0);
    subscription.release(); feed.dispose();
  });
  await check("released task requests cannot overwrite a new subscription", async () => {
    const requests = [];
    const feed = load("src/taskFeed.ts", ["useTaskFeed", "tasks"], {
      listTasks: () => { const request = deferred(); requests.push(request); return request.promise; },
    });
    const previous = feed.useTaskFeed();
    previous.release();
    const current = feed.useTaskFeed();
    previous.release();
    requests[0].resolve([{ taskId: "old" }]); await flush();
    assert.equal(feed.tasks.value.length, 0);
    requests[1].resolve([{ taskId: "new", status: "running" }]); await flush();
    assert.equal(feed.tasks.value[0].taskId, "new");
    assert.ok(feed.clock.delays().includes(2000));
    current.release();
    assert.equal(feed.clock.delays().length, 0);
    feed.dispose();
  });
  await check("a refresh requested by a task watcher also drains", async () => {
    let calls = 0;
    let queued = false;
    const feed = load("src/taskFeed.ts", ["useTaskFeed", "tasks", "refresh"], { listTasks: async () => { calls++; return []; } });
    const stop = vue.watch(feed.tasks, () => { if (!queued) { queued = true; void feed.refresh(); } });
    const subscription = feed.useTaskFeed();
    await flush();
    assert.equal(calls, 2);
    stop(); subscription.release(); feed.dispose();
  });
  await check("waitForTaskCompletion wakes immediately on matching task-changed without waiting for fallback", async () => {
    let emitTaskEvent;
    let status = "running";
    let reads = 0;
    const feed = load("src/taskFeed.ts", ["waitForTaskCompletion"], {
      listen: async (_, callback) => { emitTaskEvent = callback; return () => {}; },
      getTask: async (id) => { reads++; return { taskId: id, status, progress: status === "success" ? 100 : 20, message: "ok" }; },
    });
    const waiting = feed.waitForTaskCompletion("task-zip-1", { fallbackMs: 2000, timeoutMs: 10000 });
    await flush();
    assert.equal(reads, 1);
    assert.ok(feed.clock.delays().includes(2000));
    status = "success";
    emitTaskEvent({ payload: { taskId: "other-task" } });
    feed.clock.fire(40);
    await flush();
    assert.equal(reads, 1);
    emitTaskEvent({ payload: { taskId: "task-zip-1" } });
    feed.clock.fire(40);
    const finished = await waiting;
    assert.equal(finished.status, "success");
    assert.equal(reads, 2);
    assert.equal(feed.clock.delays().length, 0);
    feed.dispose();
  });
}

async function overviewChecks() {
  for (const staleFails of [false, true]) {
    await check(`forced cloud overview rejects stale ${staleFails ? "failure" : "success"}`, async () => {
      const requests = [];
      const detail = load("src/components/GameDetailPage.vue", ["loadCloudSaveOverview", "cloudSaveStatus", "cloudSaveLoading", "cloudSaveError"], {
        getCloudSaveOverview: () => { const request = deferred(); requests.push(request); return request.promise; },
      });
      const previous = detail.loadCloudSaveOverview();
      assert.equal(detail.loadCloudSaveOverview(), previous);
      const current = detail.loadCloudSaveOverview(true);
      assert.notEqual(previous, current);
      assert.equal(requests.length, 2);
      requests[1].resolve({ status: { syncState: "local_ahead" }, versions: [] });
      await current;
      if (staleFails) requests[0].reject(new Error("old request failed"));
      else requests[0].resolve({ status: { syncState: "cloud_ahead" }, versions: [] });
      await previous;
      assert.equal(detail.cloudSaveStatus.value.syncState, "local_ahead");
      assert.equal(detail.cloudSaveError.value, "");
      assert.equal(detail.cloudSaveLoading.value, false);
      detail.dispose();
    });
  }
  await check("unmounted cloud overview cannot publish", async () => {
    const request = deferred();
    const detail = load("src/components/GameDetailPage.vue", ["loadCloudSaveOverview", "cloudSaveStatus"], { getCloudSaveOverview: () => request.promise });
    const pending = detail.loadCloudSaveOverview();
    detail.dispose();
    request.resolve({ status: { syncState: "cloud_ahead" }, versions: [] });
    await pending;
    assert.equal(detail.cloudSaveStatus.value, null);
  });
  await check("conflict sync state opens the cloud save drawer when clicking sync latest", async () => {
    const toasts = [];
    const detail = load("src/components/GameDetailPage.vue", ["cloudSaveStatus", "cloudSaveLoaded", "cloudSaveLoading", "cloudSaveDrawerOpen", "baiduStatus", "baiduConfig", "syncLatestSave"], {
      defineProps: () => ({ game: { ...gameA, saveProfileId: "profile-a" } }),
      showToast: (msg, opts) => toasts.push({ msg, opts }),
    });
    detail.baiduConfig.value = { configured: true };
    detail.baiduStatus.value = { authorized: true, expired: false };
    detail.cloudSaveLoaded.value = true;
    detail.cloudSaveLoading.value = false;
    detail.cloudSaveStatus.value = { syncState: "conflict" };
    await detail.syncLatestSave();
    assert.equal(detail.cloudSaveDrawerOpen.value, true);
    assert.equal(toasts.length, 1);
    assert.equal(toasts[0].opts.kind, "warning");
    detail.dispose();
  });
  await check("detail page catches fast-completing auto cloud save sync and invalidates cloud cache", async () => {
    const tasksRef = vue.ref([
      { taskId: "old-sync", gameUid: gameA.gameUid, taskType: "sync_cloud_save", status: "success" },
    ]);
    let cloudInvalidations = 0;
    let overviewCalls = 0;
    const emitted = [];
    const detail = load("src/components/GameDetailPage.vue", ["cloudSaveStatus"], {
      defineProps: () => ({ game: { ...gameA, saveProfileId: "profile-a" } }),
      defineEmits: () => (...event) => emitted.push(event),
      useTaskFeed: () => ({ tasks: tasksRef, loading: vue.ref(false), error: vue.ref(""), refresh: async () => {}, release() {} }),
      invalidateCloudCaches: () => { cloudInvalidations++; },
      getBaiduStatus: async () => ({ authorized: true, expired: false }),
      getBaiduConfig: async () => ({ configured: true, autoSyncSave: true, checkCloudSaveOnLaunch: false }),
      getGameDetailView: async () => ({ precheck: { canLaunch: true }, versions: [], runtime: null, bodyVersions: [], saveProfile: null }),
      getCloudSaveOverview: async () => {
        overviewCalls++;
        return { status: { syncState: "synced" }, versions: [] };
      },
    });
    await flush();
    assert.equal(cloudInvalidations, 0);
    assert.equal(overviewCalls, 0);

    // 模拟自动云同步在 80ms 防抖窗口内直接以 success 出现（从未被看到过 running）
    tasksRef.value = [
      { taskId: "fast-auto-sync", gameUid: gameA.gameUid, taskType: "sync_cloud_save", status: "success" },
      ...tasksRef.value,
    ];
    await flush();
    assert.equal(cloudInvalidations, 1);
    assert.equal(overviewCalls, 1);
    assert.equal(detail.cloudSaveStatus.value.syncState, "synced");
    assert.ok(emitted.some(e => e[0] === "refresh"));
    detail.dispose();
  });
}

async function cloudOperationChecks() {
  await check("deletion owns the confirmation window and blocks duplicate submission", async () => {
    const confirmation = deferred();
    let confirms = 0;
    const started = [];
    const app = load("src/App.vue", appFields, {
      confirmAction: () => ++confirms === 1 ? confirmation.promise : Promise.resolve(true),
      deleteRemoteBodyPackage: async uid => { started.push(uid); return "task-a"; },
      getTask: async () => ({ status: "running", progress: 30, message: "deleting" }),
    });
    app.activePage.value = "store";
    const pending = app.deleteCloudVersion(gameA, version);
    await app.deleteCloudVersion(gameB, version);
    assert.equal(app.cloudInstallUid.value, gameA.gameUid);
    assert.equal(confirms, 1);
    confirmation.resolve(true); await pending;
    assert.deepEqual(started, [gameA.gameUid]);
    assert.equal(app.cloudOperationTaskId.value, "task-a");
    app.dispose();
  });
  for (const cancelAt of [1, 2]) {
    await check(`cancelling deletion confirmation ${cancelAt} releases ownership`, async () => {
      let confirms = 0;
      let started = false;
      const app = load("src/App.vue", appFields, {
        confirmAction: async () => ++confirms !== cancelAt,
        deleteRemoteBodyPackage: async () => { started = true; return "unexpected"; },
      });
      await app.deleteCloudVersion(gameA, version);
      assert.equal(app.cloudInstallUid.value, "");
      assert.equal(started, false);
      app.dispose();
    });
  }
  for (const watcher of ["watchCloudInstall", "watchCloudDeletion"]) {
    await check(`${watcher} reconnects after a transient read failure`, async () => {
      let task = null;
      const app = load("src/App.vue", appFields, {
        getTask: async () => { if (!task) throw new Error("temporary IPC error"); return task; },
      });
      app.activePage.value = "store";
      const generation = app.beginCloudOperation(gameA, "starting");
      app.cloudOperationTaskId.value = "task-a";
      await app[watcher]("task-a", gameA, generation);
      assert.equal(app.cloudInstallUid.value, gameA.gameUid);
      assert.ok(app.clock.delays().includes(2000));
      task = { status: "running", progress: 42, message: "working" };
      app.clock.fire(2000); await flush();
      assert.equal(app.cloudInstallProgress.value, 42);
      assert.equal(app.cloudInstallMessage.value, "working");
      task = { status: "success", progress: 100, message: "done" };
      app.clock.fire(700); await flush();
      assert.equal(app.cloudInstallUid.value, "");
      assert.equal(app.cloudFeedbackGameKey.value, gameA.gameKey);
      assert.ok(app.cloudInstallNotice.value.includes(gameA.displayName));
      app.clock.fire(5000);
      assert.equal(app.cloudInstallNotice.value, "");
      app.dispose();
    });
    for (const staleFails of [false, true]) {
      await check(`${watcher} ignores a previous operation's ${staleFails ? "failure" : "success"}`, async () => {
        const request = deferred();
        const app = load("src/App.vue", appFields, { getTask: () => request.promise });
        const oldGeneration = app.beginCloudOperation(gameA, "first");
        app.cloudOperationTaskId.value = "task-a";
        const pending = app[watcher]("task-a", gameA, oldGeneration);
        app.endCloudOperation();
        app.beginCloudOperation(gameB, "second");
        app.cloudOperationTaskId.value = "task-b";
        if (staleFails) request.reject(new Error("obsolete request failed"));
        else request.resolve({ status: "success", progress: 100, message: "old completion" });
        await pending;
        assert.equal(app.cloudInstallUid.value, gameB.gameUid);
        assert.equal(app.cloudInstallMessage.value, "second");
        assert.equal(app.cloudInstallNotice.value, "");
        app.dispose();
      });
    }
    await check(`${watcher} exits safely when a finished record has been removed`, async () => {
      const app = load("src/App.vue", appFields, { getTask: async () => { throw new Error("task not found"); } });
      app.activePage.value = "store";
      const generation = app.beginCloudOperation(gameA, "starting");
      app.cloudOperationTaskId.value = "task-a";
      await app[watcher]("task-a", gameA, generation);
      assert.equal(app.cloudInstallUid.value, "");
      assert.equal(app.clock.delays().includes(2000), false);
      assert.ok(app.cloudInstallError.value.includes("任务记录已不存在"));
      app.dispose();
    });
  }
}

async function navigationChecks() {
  for (const source of ["runtime", "launch"]) {
    await check(`late ${source} result preserves subsequent navigation`, async () => {
      const request = deferred();
      const app = load("src/App.vue", ["quickLaunch", "activePage", "selectedGame"], {
        getGameRuntime: () => source === "runtime" ? request.promise : Promise.resolve(null),
        launchGame: () => source === "launch" ? request.promise : Promise.resolve("task"),
      });
      const pending = app.quickLaunch(gameA);
      await flush();
      app.activePage.value = "settings";
      request.resolve(source === "runtime" ? null : "task");
      await pending;
      assert.equal(app.activePage.value, "settings");
      assert.equal(app.selectedGame.value, null);
      app.dispose();
    });
  }
  await check("repeated quick launch submits once and still opens its result", async () => {
    const request = deferred();
    let launches = 0;
    const app = load("src/App.vue", ["quickLaunch", "activePage", "selectedGame"], {
      getGameRuntime: () => request.promise,
      launchGame: async () => { launches++; return "task"; },
    });
    const pending = app.quickLaunch(gameA);
    await app.quickLaunch(gameA);
    request.resolve(null); await pending;
    assert.equal(launches, 1);
    assert.equal(app.activePage.value, "detail");
    assert.equal(app.selectedGame.value.gameUid, gameA.gameUid);
    app.dispose();
  });
  await check("quickLaunch warns when checkCloudSaveOnLaunch detects newer cloud save and lets user cancel to inspect", async () => {
    const protectedGame = { ...gameA, saveProfileId: "profile-a" };
    let launches = 0;
    let confirmDecision = false;
    const app = load("src/App.vue", ["quickLaunch", "activePage", "selectedGame"], {
      getGameRuntime: async () => null,
      getBaiduConfig: async () => ({ checkCloudSaveOnLaunch: true }),
      getBaiduStatus: async () => ({ authorized: true, expired: false }),
      getCloudSaveOverview: async () => ({ status: { syncState: "cloud_ahead" }, versions: [] }),
      confirmAction: async () => confirmDecision,
      launchGame: async () => { launches++; return "task-1"; },
    });
    await app.quickLaunch(protectedGame);
    assert.equal(launches, 0);
    assert.equal(app.activePage.value, "detail");
    assert.equal(app.selectedGame.value.gameUid, protectedGame.gameUid);

    app.activePage.value = "library";
    confirmDecision = true;
    await app.quickLaunch(protectedGame);
    assert.equal(launches, 1);
    app.dispose();
  });
  await check("quickLaunch aborts launch if user navigates away during cloud precheck and opens cloud drawer on cancel", async () => {
    const cloudCheck = deferred();
    let launched = 0;
    const app = load("src/App.vue", ["activePage", "selectedGameOpenCloudDrawer", "quickLaunch"], {
      getGameRuntime: async () => null,
      getBaiduConfig: async () => ({ configured: true, checkCloudSaveOnLaunch: true }),
      getBaiduStatus: async () => ({ authorized: true, expired: false, refreshError: null }),
      getCachedCloudSaveOverview: () => null,
      getCloudSaveOverview: () => cloudCheck.promise,
      confirmAction: async () => false,
      launchGame: async () => { launched++; return "task-1"; },
    });
    const pending = app.quickLaunch({ ...gameA, saveProfileId: "profile-a" });
    await flush();
    app.activePage.value = "settings";
    cloudCheck.resolve({ status: { syncState: "synced" }, versions: [] });
    await pending;
    assert.equal(launched, 0);
    assert.equal(app.activePage.value, "settings");

    const app2 = load("src/App.vue", ["activePage", "selectedGameOpenCloudDrawer", "quickLaunch"], {
      getGameRuntime: async () => null,
      getBaiduConfig: async () => ({ configured: true, checkCloudSaveOnLaunch: true }),
      getBaiduStatus: async () => ({ authorized: true, expired: false, refreshError: null }),
      getCachedCloudSaveOverview: () => ({ data: { status: { syncState: "cloud_ahead" }, versions: [] }, stale: false }),
      confirmAction: async () => false,
      launchGame: async () => { launched++; return "task-2"; },
    });
    await app2.quickLaunch({ ...gameA, saveProfileId: "profile-a" });
    assert.equal(launched, 0);
    assert.equal(app2.activePage.value, "detail");
    assert.equal(app2.selectedGameOpenCloudDrawer.value, true);
    app.dispose();
    app2.dispose();
  });
  await check("detail page launch rechecks cloud overview when cached overview is stale", async () => {
    let overviewCalls = 0;
    let launched = 0;
    const detail = load("src/components/GameDetailPage.vue", [
      "precheck", "baiduConfig", "baiduStatus", "cloudSaveLoaded", "cloudSaveLoading",
      "cloudSaveStatus", "cloudSaveDrawerOpen", "start",
    ], {
      defineProps: () => ({ game: { ...gameA, saveProfileId: "profile-a" } }),
      getCachedCloudSaveOverview: () => ({ data: { status: { syncState: "synced" }, versions: [] }, stale: true }),
      getCloudSaveOverview: async () => {
        overviewCalls++;
        return { status: { syncState: "cloud_ahead", latestCloudCreatedAt: "1700000000" }, versions: [] };
      },
      confirmAction: async () => false,
      launchGame: async () => { launched++; return "task-1"; },
    });
    detail.precheck.value = { canLaunch: true };
    detail.baiduConfig.value = { configured: true, checkCloudSaveOnLaunch: true };
    detail.baiduStatus.value = { authorized: true, expired: false };
    detail.cloudSaveLoaded.value = true;
    detail.cloudSaveLoading.value = false;
    detail.cloudSaveStatus.value = { syncState: "synced" };

    await detail.start();
    assert.equal(overviewCalls, 1);
    assert.equal(launched, 0);
    assert.equal(detail.cloudSaveDrawerOpen.value, true);
    detail.dispose();
  });
  await check("quickLaunch degrades cleanly on cloud precheck timeout or error and always clears pending state", async () => {
    const hungOverview = deferred();
    let launched = 0;
    const app = load("src/App.vue", ["activePage", "quickLaunchPending", "quickLaunch"], {
      getGameRuntime: async () => null,
      getBaiduConfig: async () => ({ configured: true, checkCloudSaveOnLaunch: true }),
      getBaiduStatus: async () => ({ authorized: true, expired: false, refreshError: null }),
      getCachedCloudSaveOverview: () => null,
      getCloudSaveOverview: () => hungOverview.promise,
      launchGame: async () => { launched++; return "task-timeout"; },
    });
    const protectedGame = { ...gameA, saveProfileId: "profile-a" };
    const launching = app.quickLaunch(protectedGame);
    await flush();
    assert.equal(app.quickLaunchPending.value.has(protectedGame.gameUid), true);
    assert.ok(app.clock.delays().includes(2500));

    // 2500ms 超时降级放行本地启动，且释放 quickLaunchPending
    app.clock.fire(2500);
    await launching;
    assert.equal(launched, 1);
    assert.equal(app.quickLaunchPending.value.has(protectedGame.gameUid), false);
    assert.equal(app.activePage.value, "detail");

    // 网络报错同样降级放行本地启动且释放 pending
    app.activePage.value = "library";
    const appErr = load("src/App.vue", ["activePage", "quickLaunchPending", "quickLaunch"], {
      getGameRuntime: async () => null,
      getBaiduConfig: async () => ({ configured: true, checkCloudSaveOnLaunch: true }),
      getBaiduStatus: async () => ({ authorized: true, expired: false, refreshError: null }),
      getCachedCloudSaveOverview: () => null,
      getCloudSaveOverview: async () => { throw new Error("network down"); },
      launchGame: async () => { launched++; return "task-neterr"; },
    });
    await appErr.quickLaunch(protectedGame);
    assert.equal(launched, 2);
    assert.equal(appErr.quickLaunchPending.value.has(protectedGame.gameUid), false);
    app.dispose();
    appErr.dispose();
  });
  await check("opening a game from transfers preserves transfers as back page and footer completion jumps to game", async () => {
    const tasks = vue.ref([]);
    const app = load("src/App.vue", ["activePage", "detailBackPage", "selectedGame", "games", "openTransferGame", "recentCompletedTransfer", "handleFooterTransferClick"], {
      useTaskFeed: () => ({ tasks, release() {} }),
      listGames: async () => [gameA],
    });
    app.games.value = [gameA];
    app.activePage.value = "transfers";
    await app.openTransferGame(gameA.gameUid);
    assert.equal(app.activePage.value, "detail");
    assert.equal(app.detailBackPage.value, "transfers");
    assert.equal(app.selectedGame.value.gameUid, gameA.gameUid);

    app.activePage.value = "library";
    tasks.value = [{ taskId: "up-1", taskType: "upload_game_body_package", category: "body_transfer", gameUid: gameA.gameUid, status: "running", progress: 40, message: "上传中" }];
    await flush();
    assert.equal(app.recentCompletedTransfer.value, null);
    tasks.value = [{ taskId: "up-1", taskType: "upload_game_body_package", category: "body_transfer", gameUid: gameA.gameUid, status: "success", progress: 100, message: "上传完成" }];
    await flush();
    assert.ok(app.recentCompletedTransfer.value?.label.includes(gameA.displayName));
    await app.handleFooterTransferClick();
    assert.equal(app.recentCompletedTransfer.value, null);
    assert.equal(app.activePage.value, "detail");
    assert.equal(app.selectedGame.value.gameUid, gameA.gameUid);
    app.dispose();
  });
  await check("rail context menu quick rename updates game name and notifies via toast", async () => {
    const toasts = [];
    const renamed = [];
    const target = { ...gameA };
    const app = load("src/App.vue", ["openRailContextMenu", "railContextMenu", "openRailRename", "railRenameGame", "railRenameValue", "submitRailRename"], {
      useToasts: () => ({ toasts: vue.ref([]), showToast: (msg, opts) => toasts.push({ msg, opts }), dismissToast() {} }),
      renameGame: async (uid, name) => { renamed.push([uid, name]); return { ...target, displayName: name }; },
    });
    app.openRailContextMenu({ clientX: 120, clientY: 200 }, target);
    assert.equal(app.railContextMenu.value.game.gameUid, target.gameUid);
    app.openRailRename(target);
    assert.equal(app.railContextMenu.value, null);
    assert.equal(app.railRenameGame.value.gameUid, target.gameUid);
    app.railRenameValue.value = "Renamed Game";
    await app.submitRailRename();
    assert.deepEqual(renamed, [[target.gameUid, "Renamed Game"]]);
    assert.equal(target.displayName, "Renamed Game");
    assert.equal(app.railRenameGame.value, null);
    assert.equal(toasts.length, 1);
    assert.equal(toasts[0].opts.kind, "success");
    app.dispose();
  });
  await check("global shortcuts focus search, navigate back, and switch views", async () => {
    let focused = false;
    let selected = false;
    const app = load("src/App.vue", ["activePage", "detailBackPage", "handleGlobalKeydown"], {
      document: {
        querySelector: (selector) => selector === ".rail-search input"
          ? { focus() { focused = true; }, select() { selected = true; } }
          : null,
      },
    });
    let prevented = false;
    app.handleGlobalKeydown({ key: "f", ctrlKey: true, metaKey: false, altKey: false, shiftKey: false, defaultPrevented: false, target: null, preventDefault() { prevented = true; } });
    assert.equal(focused, true);
    assert.equal(selected, true);
    assert.equal(prevented, true);

    app.handleGlobalKeydown({ key: "2", ctrlKey: true, metaKey: false, altKey: false, shiftKey: false, defaultPrevented: false, target: null, preventDefault() {} });
    assert.equal(app.activePage.value, "store");

    app.activePage.value = "detail";
    app.detailBackPage.value = "storage";
    app.handleGlobalKeydown({ key: "ArrowLeft", ctrlKey: false, metaKey: false, altKey: true, shiftKey: false, defaultPrevented: false, target: null, preventDefault() {} });
    assert.equal(app.activePage.value, "storage");

    app.activePage.value = "detail";
    app.detailBackPage.value = "transfers";
    app.handleGlobalKeydown({ key: "Escape", ctrlKey: false, metaKey: false, altKey: false, shiftKey: false, defaultPrevented: false, target: null, preventDefault() {} });
    assert.equal(app.activePage.value, "transfers");
    app.dispose();
  });
  await check("toast queue caps at three items and auto-dismisses after duration", async () => {
    const mod = load("src/toast.ts", ["useToasts", "showToast", "dismissToast"]);
    const { toasts } = mod.useToasts();
    mod.showToast("t1", { durationMs: 1000 });
    mod.showToast("t2", { durationMs: 1000 });
    mod.showToast("t3", { durationMs: 1000 });
    mod.showToast("t4", { durationMs: 1000 });
    assert.deepEqual(toasts.value.map((t) => t.message), ["t2", "t3", "t4"]);
    mod.clock.fire(1000);
    assert.equal(toasts.value.length, 0);
    mod.dispose();
  });
  await check("cross-page cache control tracks storage and cloud slices independently and clears on account reset", async () => {
    let now = 5_000_000;
    let coverClears = 0;
    const ctrl = load("src/cacheControl.ts", [
      "getStorageCacheEpoch", "getCloudCacheEpoch",
      "getCachedStorageOverview", "rememberStorageOverview",
      "getCachedSettingsSnapshot", "rememberSettingsSnapshot",
      "invalidateLocalStorageCaches", "invalidateCloudCaches",
      "resetViewCachesForTest",
    ], {
      Date: { now: () => now },
      clearCloudGameCoverCache: () => { coverClears++; },
    });
    ctrl.resetViewCachesForTest();
    const sEpoch = ctrl.getStorageCacheEpoch();
    const cEpoch = ctrl.getCloudCacheEpoch();
    ctrl.rememberStorageOverview({ totalBytes: 100, games: [] }, "10:00:00", sEpoch);
    ctrl.rememberSettingsSnapshot({ config: { appKey: "k1" }, library: { totalBytes: 100 }, quota: { used: 50 } }, { refreshAll: true, libraryEpoch: sEpoch, cloudEpoch: cEpoch });

    assert.equal(ctrl.getCachedStorageOverview().stale, false);
    assert.equal(ctrl.getCachedSettingsSnapshot().staleLibrary, false);
    assert.equal(ctrl.getCachedSettingsSnapshot().staleCloud, false);

    // 本地存储变更：只让存储总览与设置页 library 分片过期，云端分片保持新鲜
    ctrl.invalidateLocalStorageCaches();
    assert.equal(ctrl.getCachedStorageOverview().stale, true);
    assert.equal(ctrl.getCachedSettingsSnapshot().staleLibrary, true);
    assert.equal(ctrl.getCachedSettingsSnapshot().staleCloud, false);

    // 过期前发起的扫描在失效后才写回：仍保持 stale，不能把陈旧结果标成新鲜
    ctrl.rememberStorageOverview({ totalBytes: 99, games: [] }, "10:00:01", sEpoch);
    assert.equal(ctrl.getCachedStorageOverview().stale, true);

    // 仅云端文件变化：只让云端分片过期，不清空配置
    ctrl.invalidateCloudCaches();
    assert.equal(ctrl.getCachedSettingsSnapshot().staleCloud, true);
    assert.equal(coverClears, 0);

    // 切换账号：彻底清空设置缓存并清掉商店封面缓存
    ctrl.invalidateCloudCaches({ accountChanged: true });
    assert.equal(ctrl.getCachedSettingsSnapshot(), null);
    assert.equal(coverClears, 1);
    ctrl.dispose();
  });
  await check("completed background tasks in App.vue trigger matching cross-page cache invalidations", async () => {
    const tasks = vue.ref([]);
    let localInvalidations = 0;
    let cloudInvalidations = 0;
    const app = load("src/App.vue", ["handleStoreInvalidated"], {
      useTaskFeed: () => ({ tasks, release() {} }),
      invalidateLocalStorageCaches: () => { localInvalidations++; },
      invalidateCloudCaches: () => { cloudInvalidations++; },
    });
    tasks.value = [{ taskId: "pkg-1", taskType: "package_game_body", category: "body_transfer", status: "success", progress: 100 }];
    await flush();
    assert.equal(localInvalidations, 1);
    assert.equal(cloudInvalidations, 0);

    tasks.value = [
      ...tasks.value,
      { taskId: "sync-1", taskType: "sync_cloud_save", category: "cloud_save_sync", status: "success", progress: 100 },
    ];
    await flush();
    assert.equal(cloudInvalidations, 1);

    app.handleStoreInvalidated({ reset: true });
    assert.equal(cloudInvalidations, 2);
    app.dispose();
  });
  await check("library-changed event invalidates local caches and forces a debounced library refresh", async () => {
    let loads = 0;
    let localInvalidations = 0;
    let latest = [gameA];
    const app = load("src/App.vue", ["loadGames", "games", "handleLibraryChanged"], {
      listGames: async () => { loads++; return latest; },
      invalidateLocalStorageCaches: () => { localInvalidations++; },
    });
    await app.loadGames(true);
    assert.equal(loads, 1);
    // 30s TTL 内普通 loadGames 不重拉
    await app.loadGames(false);
    assert.equal(loads, 1);
    // 后端广播 library-changed 后，防抖合并为一次强制刷新并联动失效本地存储缓存
    latest = [gameA, gameB];
    app.handleLibraryChanged();
    app.handleLibraryChanged();
    assert.equal(localInvalidations, 2);
    app.clock.fire(120);
    await flush();
    assert.equal(loads, 2);
    assert.equal(app.games.value.length, 2);
    app.dispose();
  });
}

async function searchAndPaginationChecks() {
  await check("store upload badges disappear for the published game after background completion", async () => {
    const { needsStoreUpload } = load("src/domain/game.ts", ["needsStoreUpload"]);
    const gameWithReminder = game => ({ ...game, pendingBodyUpload: { packageVersionIds: ["new"] } });
    const tasks = vue.ref([]);
    let latest = [gameWithReminder(gameA), gameWithReminder(gameB)];
    const app = load("src/App.vue", ["loadGames", "pendingStoreUploadKeys"], {
      needsStoreUpload,
      useTaskFeed: () => ({ tasks, release() {} }),
      listGames: async () => latest,
    });
    await app.loadGames(true);
    assert.deepEqual([...app.pendingStoreUploadKeys.value], [gameA.gameKey, gameB.gameKey]);
    latest = [gameA, gameWithReminder(gameB)];
    tasks.value = [{ taskId: "upload", taskType: "upload_game_body_package", status: "success" }];
    await flush();
    app.clock.fire(120);
    await flush();
    assert.deepEqual([...app.pendingStoreUploadKeys.value], [gameB.gameKey]);
    assert.equal(needsStoreUpload(gameWithReminder({ ...gameA, health: "broken" })), false);
    app.dispose();
  });
  await check("body recovery opens the store on page one with the current game key", async () => {
    const requests = [];
    const app = load("src/App.vue", ["findGameInStore", "storeSearch", "librarySearch", "activePage", "storePage"], {
      listCloudGames: async (page, _, keyword) => { requests.push([page, keyword]); return emptyPage; },
    });
    app.activePage.value = "detail";
    app.librarySearch.value = "library term";
    app.storePage.value = 3;
    app.findGameInStore(gameA);
    await flush();
    app.clock.fire(280);
    await flush();
    assert.equal(app.activePage.value, "store");
    assert.equal(app.storeSearch.value, gameA.gameKey);
    assert.equal(app.librarySearch.value, "library term");
    assert.deepEqual(requests, [[1, gameA.gameKey]]);
    app.dispose();
  });
  await check("local body recovery submits the selected folder for the same game", async () => {
    const calls = [];
    const game = { ...gameA, lifecycle: "needs_repair", launch: { executableRelativePath: "game.exe" } };
    const detail = load("src/components/GameDetailPage.vue", ["needsGameBody", "precheck", "updateBody"], {
      defineProps: () => ({ game }),
      open: async () => "E:\\RecoveredGame",
      confirmAction: async () => true,
      updateGameBody: async (uid, folder) => { calls.push([uid, folder]); return "body-task"; },
      getTask: async () => ({ status: "running", progress: 1, message: "复制中" }),
      getGameRuntime: async () => null,
    });
    detail.precheck.value = { bodyDirectoryExists: false, executableExists: false };
    assert.equal(detail.needsGameBody.value, true);
    await detail.updateBody();
    assert.deepEqual(calls, [[game.gameUid, "E:\\RecoveredGame"]]);
    detail.precheck.value = { bodyDirectoryExists: true, executableExists: true };
    assert.equal(detail.needsGameBody.value, false);
    detail.dispose();
  });
  await check("library and store searches are isolated and leaving cancels debounce", async () => {
    const requests = [];
    const app = load("src/App.vue", ["librarySearch", "storeSearch", "openStore", "activePage"], {
      listCloudGames: async (_, __, keyword) => { requests.push(keyword); return emptyPage; },
    });
    app.librarySearch.value = "local"; await flush();
    app.openStore(); await flush();
    assert.deepEqual(requests, [""]);
    app.storeSearch.value = "cloud"; await flush();
    app.activePage.value = "library";
    app.clock.fire(280); await flush();
    assert.deepEqual(requests, [""]);
    assert.equal(app.librarySearch.value, "local");
    assert.equal(app.storeSearch.value, "cloud");
    app.openStore(); await flush();
    assert.deepEqual(requests, ["", "cloud"]);
    app.dispose();
  });
  await check("old search results cannot publish during the next debounce", async () => {
    const requests = [];
    const app = load("src/App.vue", ["storeSearch", "openStore", "cloudGames"], {
      listCloudGames: () => { const request = deferred(); requests.push(request); return request.promise; },
    });
    app.openStore();
    app.storeSearch.value = "new"; await flush();
    requests[0].resolve({ ...emptyPage, games: [gameA] }); await flush();
    assert.equal(app.cloudGames.value.length, 0);
    app.clock.fire(280); await flush();
    requests[1].resolve({ ...emptyPage, games: [gameB] }); await flush();
    assert.equal(app.cloudGames.value[0].gameUid, gameB.gameUid);
    app.dispose();
  });
  await check("pagination clamps using the displayed games after a refresh", async () => {
    const fixtures = activeCount => Array.from({ length: 25 }, (_, index) => ({
      gameUid: `game-${index}`, displayName: `Game ${index}`, health: index < activeCount ? "ready" : "needs_setup",
    }));
    const app = load("src/App.vue", ["loadGames", "games", "libraryPage", "libraryPageCount", "pagedGames"], { listGames: async () => fixtures(5) });
    app.games.value = fixtures(18);
    app.libraryPage.value = 2;
    await app.loadGames(true);
    assert.equal(app.libraryPage.value, 1);
    assert.equal(app.libraryPageCount.value, 1);
    assert.equal(app.pagedGames.value.length, 5);
    app.dispose();
  });
}

async function optionalSaveProtectionChecks() {
  await check("adding without save protection requires consent and completes once", async () => {
    const pending = { ...gameA, lifecycle: "pending_setup" };
    const active = { ...gameA, saveProtectionSkipped: true };
    const decision = deferred();
    const calls = [];
    let confirms = 0;
    const wizard = load("src/components/AddGameWizard.vue", ["completedGame", "phase", "resumeSetup", "finishWithoutSaveProtection"], {
      getPendingGameSetup: async () => ({ game: pending, validationOnly: false }),
      previewSaveScopes: async () => null,
      confirmAction: async () => (++confirms === 1 ? false : decision.promise),
      finishAddGameWithoutSaveProtection: async uid => { calls.push(uid); return active; },
    });
    await wizard.resumeSetup();
    wizard.phase.value = "review";
    await wizard.finishWithoutSaveProtection();
    assert.equal(wizard.phase.value, "review");
    assert.deepEqual(calls, []);
    const submitted = wizard.finishWithoutSaveProtection();
    await wizard.finishWithoutSaveProtection();
    assert.equal(confirms, 2);
    decision.resolve(true);
    await submitted;
    assert.deepEqual(calls, [pending.gameUid]);
    assert.deepEqual(wizard.completedGame.value, active);
    assert.equal(wizard.phase.value, "done");
    wizard.dispose();
  });
  for (const skipped of [false, true]) {
    await check(`an existing unprotected game opens setup without reimporting (skipped=${skipped})`, async () => {
      const active = { ...gameA, saveProtectionSkipped: skipped };
      const events = [];
      let removed = 0;
      const wizard = load("src/components/AddGameWizard.vue", ["completedGame", "phase", "configuringExistingGame", "resumeSetup", "abandonPendingGame"], {
        defineEmits: () => (...event) => events.push(event),
        getPendingGameSetup: async () => ({ game: active, validationOnly: false }),
        previewSaveScopes: async () => null,
        discardPendingGame: async () => { removed++; },
      });
      await wizard.resumeSetup();
      assert.equal(wizard.configuringExistingGame.value, true);
      assert.equal(wizard.phase.value, "ready");
      await wizard.abandonPendingGame();
      assert.equal(removed, 0);
      assert.deepEqual(events.at(-1), ["completed", active]);
      assert.deepEqual(wizard.completedGame.value, active);
      wizard.dispose();
    });
  }
  await check("leaving existing game setup cancels learning once and never removes the game", async () => {
    const cancelled = deferred();
    const events = [];
    let cancellations = 0;
    let removals = 0;
    const wizard = load("src/components/AddGameWizard.vue", ["phase", "session", "resumeSetup", "abandonPendingGame"], {
      defineEmits: () => (...event) => events.push(event),
      getPendingGameSetup: async () => ({ game: gameA, session: { sessionId: "session-a" }, validationOnly: false }),
      cancelSaveLearning: async () => { cancellations++; await cancelled.promise; },
      discardPendingGame: async () => { removals++; },
    });
    await wizard.resumeSetup();
    assert.equal(wizard.phase.value, "capturing");
    const leaving = wizard.abandonPendingGame();
    await wizard.abandonPendingGame();
    assert.equal(cancellations, 1);
    assert.equal(events.filter(event => event[0] === "completed").length, 0);
    cancelled.resolve();
    await leaving;
    assert.equal(wizard.session.value, null);
    assert.equal(removals, 0);
    assert.deepEqual(events.at(-1), ["completed", gameA]);
    wizard.dispose();
  });
  await check("failed learning cancellation keeps existing game setup open", async () => {
    const events = [];
    const wizard = load("src/components/AddGameWizard.vue", ["session", "error", "resumeSetup", "abandonPendingGame"], {
      defineEmits: () => (...event) => events.push(event),
      getPendingGameSetup: async () => ({ game: gameA, session: { sessionId: "session-a" }, validationOnly: false }),
      cancelSaveLearning: async () => { throw new Error("cancel failed"); },
    });
    await wizard.resumeSetup();
    await wizard.abandonPendingGame();
    assert.equal(wizard.session.value.sessionId, "session-a");
    assert.match(wizard.error.value, /cancel failed/);
    assert.equal(events.filter(event => event[0] === "completed").length, 0);
    wizard.dispose();
  });
  await check("enabling protection later keeps game identity and clears the skipped flag", async () => {
    const active = { ...gameA, saveProtectionSkipped: true };
    const protectedGame = { ...active, saveProtectionSkipped: false, saveProfileId: "profile-a" };
    const calls = [];
    const wizard = load("src/components/AddGameWizard.vue", ["phase", "completedGame", "reviewScopes", "resumeSetup", "confirm"], {
      getPendingGameSetup: async () => ({ game: active, validationOnly: false }),
      previewSaveScopes: async () => null,
      confirmSaveProfile: async (uid, scopes) => { calls.push({ uid, scopes }); return { profileId: "profile-a" }; },
      getGame: async () => protectedGame,
    });
    await wizard.resumeSetup();
    wizard.phase.value = "review";
    wizard.reviewScopes.value = [{ confirmedFiles: ["slot.sav"] }];
    await wizard.confirm();
    assert.equal(calls.length, 1);
    assert.equal(calls[0].uid, gameA.gameUid);
    assert.equal(wizard.phase.value, "done");
    assert.deepEqual(wizard.completedGame.value, protectedGame);
    wizard.dispose();
  });
  await check("setting protection requires an idle installed game and hides invalid save actions", async () => {
    const events = [];
    let updates = 0;
    const detail = load("src/components/GameDetailPage.vue", ["precheck", "runtime", "busy", "saveProtectionEnabled", "canConfigureSaveProtection", "canUploadSave", "configureSaveProtection", "changeKeepVersions"], {
      defineEmits: () => (...event) => events.push(event),
      updateSaveProfileKeepVersions: async () => { updates++; },
    });
    assert.equal(detail.saveProtectionEnabled.value, false);
    assert.equal(detail.canConfigureSaveProtection.value, true);
    assert.equal(detail.canUploadSave.value, false);
    detail.configureSaveProtection();
    assert.equal(events.length, 0);
    detail.precheck.value = { canLaunch: true, saveProfileReady: false };
    detail.runtime.value = { status: "running" };
    detail.configureSaveProtection();
    assert.equal(events.length, 0);
    detail.runtime.value = null;
    detail.busy.value = true;
    detail.configureSaveProtection();
    assert.equal(events.length, 0);
    detail.busy.value = false;
    detail.configureSaveProtection();
    assert.deepEqual(events, [["resumeSetup"]]);
    await detail.changeKeepVersions(3);
    assert.equal(updates, 0);
    detail.dispose();
  });
}

async function addGameWizardChecks() {
  await check("wizard form fills defaults, intercepts large source warning, and retries with allowLargeSource", async () => {
    const pendingGame = { ...gameA, lifecycle: "pending_setup" };
    const submitted = [];
    const emitted = [];
    const wizard = load("src/components/AddGameWizard.vue", [
      "phase", "displayName", "gameKey", "sourcePath", "executablePath",
      "showLargeConfirmModal", "largeConfirmMessage", "error", "completedGame",
      "resumeSetup", "chooseSource", "chooseExecutable", "start", "handleConfirmLargeSource",
    ], {
      defineProps: () => ({}),
      defineEmits: () => (...event) => emitted.push(event),
      getPendingGameSetup: async () => ({ game: null, session: null, validationOnly: false, taskId: null, taskType: null }),
      open: async options => (options.directory ? "D:\\Downloads\\Hollow Knight" : "D:\\Downloads\\Hollow Knight\\hollow_knight.exe"),
      startAddGameTask: async payload => { submitted.push(payload); return `add-${submitted.length}`; },
      getTask: async id => (id === "add-1"
        ? { taskId: id, taskType: "add_game", status: "failed", progress: 2, message: "扫描中断", error: "LARGE_SOURCE_REQUIRED:已扫描游戏大小至少为 4.20 GB，超过 3 GB。" }
        : { taskId: id, taskType: "add_game", status: "success", progress: 100, message: "完成", result: pendingGame }),
      previewSaveScopes: async () => ({ sessionId: "", eventCaptureMode: "preview", confidence: 0, changedFiles: [], scopeDrafts: [], notes: [] }),
    });

    await wizard.resumeSetup();
    await wizard.chooseSource();
    assert.equal(wizard.displayName.value, "Hollow Knight");
    assert.equal(wizard.gameKey.value, "hollow knight");
    await wizard.chooseExecutable();
    assert.equal(wizard.executablePath.value, "D:\\Downloads\\Hollow Knight\\hollow_knight.exe");

    await wizard.start();
    assert.equal(submitted.length, 1);
    assert.equal(submitted[0].allowLargeSource, false);
    assert.equal(wizard.phase.value, "form");
    assert.equal(wizard.showLargeConfirmModal.value, true);
    assert.match(wizard.largeConfirmMessage.value, /4\.20 GB/);
    assert.equal(wizard.error.value, "");

    wizard.handleConfirmLargeSource();
    await flush();
    assert.equal(submitted.length, 2);
    assert.equal(submitted[1].allowLargeSource, true);
    assert.equal(wizard.showLargeConfirmModal.value, false);
    assert.equal(wizard.phase.value, "ready");
    assert.deepEqual(wizard.completedGame.value, pendingGame);
    assert.ok(emitted.some(event => event[0] === "pending" && event[1] === pendingGame.gameUid));
    wizard.dispose();
  });

  await check("wizard watchTask wakes on matching task-changed events and recovers from transient getTask errors", async () => {
    const pendingGame = { ...gameA, lifecycle: "pending_setup" };
    let taskListener;
    let reads = 0;
    let mode = "running";
    const wizard = load("src/components/AddGameWizard.vue", [
      "phase", "displayName", "sourcePath", "executablePath", "progress", "error", "start",
    ], {
      defineProps: () => ({}),
      onMounted: callback => callback(),
      getPendingGameSetup: async () => ({ game: null, session: null, validationOnly: false, taskId: null, taskType: null }),
      subscribeTaskChanged: callback => { taskListener = callback; return () => { taskListener = null; }; },
      startAddGameTask: async () => "task-copy-1",
      previewSaveScopes: async () => ({ sessionId: "", eventCaptureMode: "preview", confidence: 0, changedFiles: [], scopeDrafts: [], notes: [] }),
      getTask: async id => {
        reads++;
        if (mode === "error") throw new Error("ipc timeout");
        if (mode === "running") return { taskId: id, taskType: "add_game", status: "running", progress: 40, message: "复制中" };
        return { taskId: id, taskType: "add_game", status: "success", progress: 100, message: "完成", result: pendingGame };
      },
    });
    await flush();
    wizard.displayName.value = "Game A";
    wizard.sourcePath.value = "D:\\GameA";
    wizard.executablePath.value = "D:\\GameA\\game.exe";

    await wizard.start();
    assert.equal(wizard.phase.value, "copying");
    assert.equal(wizard.progress.value, 40);
    assert.equal(reads, 1);
    assert.ok(wizard.clock.delays().includes(2500));

    // 不匹配的 taskId 事件不唤醒
    taskListener({ taskId: "other-task" });
    wizard.clock.fire(60);
    await flush();
    assert.equal(reads, 1);

    // 临时失败后切入 1200ms 重试
    mode = "error";
    taskListener({ taskId: "task-copy-1" });
    wizard.clock.fire(60);
    await flush();
    assert.equal(reads, 2);
    assert.match(wizard.error.value, /读取任务状态暂时失败/);
    assert.ok(wizard.clock.delays().includes(1200));

    // 重试成功并推进到 ready
    mode = "success";
    wizard.clock.fire(1200);
    await flush();
    assert.equal(reads, 3);
    assert.equal(wizard.phase.value, "ready");
    assert.equal(wizard.error.value, "");
    wizard.dispose();
  });

  await check("wizard auto-infers draft scopes on ready, ignores stale inference responses, and switches cleanly between draft and full learning", async () => {
    const pendingGame = { ...gameA, lifecycle: "pending_setup" };
    const requests = [];
    const wizard = load("src/components/AddGameWizard.vue", [
      "phase", "inferredDrafts", "reviewScopes", "isPreviewDraft",
      "resumeSetup", "inferDraftsAhead", "openInferredDraft", "backToFullLearning",
    ], {
      defineProps: () => ({ gameUid: pendingGame.gameUid }),
      getPendingGameSetup: async () => ({ game: pendingGame, session: null, validationOnly: false, taskId: null, taskType: null }),
      previewSaveScopes: () => { const req = deferred(); requests.push(req); return req.promise; },
    });

    await wizard.resumeSetup();
    await flush();
    assert.equal(wizard.phase.value, "ready");
    assert.equal(requests.length, 1);

    // 强制重推产生新代次，旧请求晚返回不得覆盖新结果
    const secondRun = wizard.inferDraftsAhead(pendingGame.gameUid, true);
    assert.equal(requests.length, 2);
    const freshDraft = {
      sessionId: "",
      eventCaptureMode: "preview",
      confidence: 0,
      changedFiles: [],
      scopeDrafts: [{
        scope: { rootPath: "C:\\Saves\\Fresh", rootType: "documents", confirmedFiles: ["fresh.sav"], includeDirectories: [], excludeExact: [], excludePatterns: [], excludeDirectories: [], unknownFilePolicy: "ignore" },
        changedFiles: [],
        proposedFiles: [],
        evidenceLevel: "review",
        evidenceReason: "只读推断",
      }],
      notes: ["fresh"],
    };
    const staleDraft = { ...freshDraft, scopeDrafts: [{ ...freshDraft.scopeDrafts[0], scope: { ...freshDraft.scopeDrafts[0].scope, rootPath: "C:\\Saves\\Stale" } }], notes: ["stale"] };

    requests[1].resolve(freshDraft);
    await secondRun;
    requests[0].resolve(staleDraft);
    await flush();
    assert.equal(wizard.inferredDrafts.value.scopeDrafts[0].scope.rootPath, "C:\\Saves\\Fresh");

    // 直接复用已推断初稿进入 review，不额外发请求
    wizard.openInferredDraft();
    assert.equal(requests.length, 2);
    assert.equal(wizard.phase.value, "review");
    assert.equal(wizard.isPreviewDraft.value, true);
    assert.equal(wizard.reviewScopes.value[0].rootPath, "C:\\Saves\\Fresh");

    // 退回完整识别应清空 review 状态且回到 ready
    wizard.backToFullLearning();
    assert.equal(wizard.phase.value, "ready");
    assert.equal(wizard.reviewScopes.value.length, 0);
    wizard.dispose();
  });

  await check("wizard learning and candidate verification promotes repeated observations, respects exclusions, and enforces canConfirm", async () => {
    const pendingGame = { ...gameA, lifecycle: "pending_setup" };
    let analyzeRound = 0;
    const baseScope = () => ({
      rootPath: "C:\\Saves\\GameA",
      rootType: "app_data",
      confirmedFiles: ["slot1.sav", "noise.tmp"],
      includeDirectories: ["slots"],
      excludeExact: [],
      excludePatterns: [],
      excludeDirectories: [],
      unknownFilePolicy: "ignore",
    });
    const wizard = load("src/components/AddGameWizard.vue", [
      "phase", "reviewScopes", "scopeEvidence", "proposedByScope", "confidence", "canConfirm", "hasReviewCandidates",
      "newFileByScope", "resumeSetup", "beginLearning", "analyze", "beginCandidateVerification",
      "removeFile", "addFile", "adoptProposedFiles", "toggleScopePolicy",
    ], {
      defineProps: () => ({ gameUid: pendingGame.gameUid }),
      getPendingGameSetup: async () => ({ game: pendingGame, session: null, validationOnly: false, taskId: null, taskType: null }),
      previewSaveScopes: async () => ({ sessionId: "", eventCaptureMode: "preview", confidence: 0, changedFiles: [], scopeDrafts: [], notes: [] }),
      startSaveLearningTask: async () => "task-learn-1",
      startSaveCandidateVerificationTask: async () => `task-verify-${analyzeRound}`,
      startFinishSaveLearningTask: async () => `task-analyze-${++analyzeRound}`,
      getTask: async id => {
        if (id === "task-learn-1") {
          return { taskId: id, taskType: "learn_saves", status: "success", progress: 100, message: "started", result: { sessionId: "sess-1", rootPid: 1001 } };
        }
        if (id === "task-verify-1") {
          return { taskId: id, taskType: "verify_save_candidates", status: "success", progress: 100, message: "started", result: { sessionId: "sess-1", rootPid: 1002 } };
        }
        if (id === "task-verify-2") {
          return { taskId: id, taskType: "verify_save_candidates", status: "success", progress: 100, message: "started", result: { sessionId: "sess-2", rootPid: 1003 } };
        }
        if (id === "task-analyze-1") {
          return {
            taskId: id, taskType: "analyze_saves", status: "success", progress: 100, message: "done",
            result: {
              sessionId: "sess-1", eventCaptureMode: "snapshot", confidence: 68, changedFiles: ["slot1.sav", "noise.tmp"], notes: [],
              scopeDrafts: [{ scope: baseScope(), changedFiles: ["slot1.sav", "noise.tmp"], proposedFiles: ["old.sav"], evidenceLevel: "review", evidenceReason: "快照差异" }],
            },
          };
        }
        // Round 2 (同 sessionId 不应误升) vs Round 3 (独立 sessionId 应升 strong，且已排除的 noise.tmp 不回流)
        const sid = id === "task-analyze-2" ? "sess-1" : "sess-2";
        return {
          taskId: id, taskType: "analyze_saves", status: "success", progress: 100, message: "done",
          result: {
            sessionId: sid, eventCaptureMode: "snapshot", confidence: 70, changedFiles: ["slot1.sav", "noise.tmp"], notes: [],
            scopeDrafts: [{ scope: baseScope(), changedFiles: ["slot1.sav", "noise.tmp"], proposedFiles: ["noise.tmp", "slot2.sav"], evidenceLevel: "review", evidenceReason: "再次快照" }],
          },
        };
      },
    });

    await wizard.resumeSetup();
    await wizard.beginLearning();
    assert.equal(wizard.phase.value, "capturing");
    await wizard.analyze();
    assert.equal(wizard.phase.value, "review");
    assert.equal(wizard.hasReviewCandidates.value, true);

    // 移除 noise.tmp 应同时写入 excludeExact
    wizard.removeFile(0, 1);
    assert.deepEqual(wizard.reviewScopes.value[0].confirmedFiles, ["slot1.sav"]);
    assert.deepEqual(wizard.reviewScopes.value[0].excludeExact, ["noise.tmp"]);

    // 同 sessionId 的验证不得提升为 strong
    await wizard.beginCandidateVerification();
    await wizard.analyze();
    assert.equal(wizard.scopeEvidence.value["c:\\saves\\gamea"].level, "review");

    // 独立 sessionId 再次观察到 slot1.sav -> 提升为 strong，且 noise.tmp 不回流
    await wizard.beginCandidateVerification();
    await wizard.analyze();
    assert.equal(wizard.scopeEvidence.value["c:\\saves\\gamea"].level, "strong");
    assert.ok(wizard.confidence.value >= 90);
    assert.ok(!wizard.reviewScopes.value[0].confirmedFiles.includes("noise.tmp"));
    assert.ok(!wizard.proposedByScope.value["c:\\saves\\gamea"].includes("noise.tmp"));

    // 采纳未变化疑似存档
    wizard.adoptProposedFiles(0);
    assert.ok(wizard.reviewScopes.value[0].confirmedFiles.includes("old.sav"));
    assert.ok(wizard.reviewScopes.value[0].confirmedFiles.includes("slot2.sav"));

    // 手动加回 noise.tmp 时应从 excludeExact 清除
    wizard.newFileByScope.value[0] = "noise.tmp";
    wizard.addFile(0);
    assert.deepEqual(wizard.reviewScopes.value[0].excludeExact, []);
    assert.ok(wizard.reviewScopes.value[0].confirmedFiles.includes("noise.tmp"));

    // 清空 confirmedFiles 后在 ignore 模式下不可确认，切回 protect（且有 includeDirectories）可确认
    wizard.reviewScopes.value[0].confirmedFiles = [];
    assert.equal(wizard.canConfirm.value, false);
    wizard.toggleScopePolicy(0);
    assert.equal(wizard.canConfirm.value, true);
    wizard.dispose();
  });

  await check("abandoning a pending new game cancels active learning and runs discardPendingGame before emitting back", async () => {
    const pendingGame = { ...gameA, lifecycle: "pending_setup" };
    const order = [];
    const emitted = [];
    const wizard = load("src/components/AddGameWizard.vue", [
      "phase", "resumeSetup", "abandonPendingGame",
    ], {
      defineProps: () => ({ gameUid: pendingGame.gameUid }),
      defineEmits: () => (...event) => emitted.push(event),
      getPendingGameSetup: async () => ({ game: pendingGame, session: { sessionId: "sess-pending" }, validationOnly: false, taskId: null, taskType: null }),
      cancelSaveLearning: async sid => { order.push(`cancel:${sid}`); },
      discardPendingGame: async uid => { order.push(`discard:${uid}`); return "task-discard-1"; },
      getTask: async id => ({ taskId: id, taskType: "remove_game", status: "success", progress: 100, message: "removed" }),
    });

    await wizard.resumeSetup();
    assert.equal(wizard.phase.value, "capturing");
    await wizard.abandonPendingGame();
    assert.deepEqual(order, ["cancel:sess-pending", `discard:${pendingGame.gameUid}`]);
    assert.deepEqual(emitted.at(-1), ["back"]);
    wizard.dispose();
  });

  await check("manual addDirectoryScope classifies managed subdirectories and prevents duplicate roots", async () => {
    const pendingGame = { ...gameA, lifecycle: "pending_setup", managedPath: "D:\\Library\\games\\game-a" };
    const picks = [
      "D:\\Library\\games\\game-a\\SaveData",
      "d:/library/games/game-a/savedata/",
      "E:\\External\\Saves",
    ];
    let pickIndex = 0;
    const wizard = load("src/components/AddGameWizard.vue", [
      "reviewScopes", "error", "resumeSetup", "addDirectoryScope",
    ], {
      defineProps: () => ({ gameUid: pendingGame.gameUid }),
      getPendingGameSetup: async () => ({ game: pendingGame, session: null, validationOnly: false, taskId: null, taskType: null }),
      previewSaveScopes: async () => ({ sessionId: "", eventCaptureMode: "preview", confidence: 0, changedFiles: [], scopeDrafts: [], notes: [] }),
      open: async () => picks[pickIndex++],
      createDefaultSaveScope: (rootPath, rootType = "custom") => ({
        rootType,
        rootPath,
        confirmedFiles: [],
        includeDirectories: ["."],
        excludeExact: [],
        excludePatterns: [],
        excludeDirectories: [],
        unknownFilePolicy: "protect",
      }),
    });

    await wizard.resumeSetup();
    await wizard.addDirectoryScope();
    assert.equal(wizard.reviewScopes.value.length, 1);
    assert.equal(wizard.reviewScopes.value[0].rootType, "managed_game");
    assert.equal(wizard.error.value, "");

    // 同一目录不同大小写和斜杠应被拒绝且不重复追加
    await wizard.addDirectoryScope();
    assert.equal(wizard.reviewScopes.value.length, 1);
    assert.match(wizard.error.value, /已在保护列表中/);

    // 外部目录标记为 custom 并清除上一次提示
    await wizard.addDirectoryScope();
    assert.equal(wizard.reviewScopes.value.length, 2);
    assert.equal(wizard.reviewScopes.value[1].rootType, "custom");
    assert.equal(wizard.error.value, "");
    wizard.dispose();
  });

  await check("wizard form keeps gameKey synced while typing, respects manual edits, and passes defaultPath on executable pick", async () => {
    const dialogCalls = [];
    const responses = [
      "D:\\Games\\FirstTitle",
      "D:\\Games\\FirstTitle\\first.exe",
      "D:\\Games\\SecondTitle",
    ];
    let idx = 0;
    const wizard = load("src/components/AddGameWizard.vue", [
      "displayName", "gameKey", "sourcePath", "executablePath",
      "handleDisplayNameInput", "handleGameKeyInput", "chooseSource", "chooseExecutable",
    ], {
      defineProps: () => ({}),
      open: async options => { dialogCalls.push(options); return responses[idx++]; },
    });

    // 连续输入 displayName 时 gameKey 必须持续同步（不能停在第一个字母）
    wizard.displayName.value = "H";
    wizard.handleDisplayNameInput();
    assert.equal(wizard.gameKey.value, "h");
    wizard.displayName.value = "Hollow   Knight";
    wizard.handleDisplayNameInput();
    assert.equal(wizard.gameKey.value, "hollow knight");

    // 用户手改 gameKey 后再改 displayName 不应覆盖 gameKey
    wizard.gameKey.value = "custom-hk";
    wizard.handleGameKeyInput();
    wizard.displayName.value = "Hollow Knight Remastered";
    wizard.handleDisplayNameInput();
    assert.equal(wizard.gameKey.value, "custom-hk");

    // 清空后重选目录自动跟随，且 chooseExecutable 必须携带 defaultPath；切换目录时清掉不在新目录内的 EXE
    wizard.displayName.value = "";
    wizard.handleDisplayNameInput();
    wizard.gameKey.value = "";
    wizard.handleGameKeyInput();
    await wizard.chooseSource();
    assert.equal(wizard.displayName.value, "FirstTitle");
    assert.equal(wizard.gameKey.value, "firsttitle");
    await wizard.chooseExecutable();
    assert.equal(dialogCalls[1].defaultPath, "D:\\Games\\FirstTitle");
    assert.equal(wizard.executablePath.value, "D:\\Games\\FirstTitle\\first.exe");

    await wizard.chooseSource();
    assert.equal(wizard.sourcePath.value, "D:\\Games\\SecondTitle");
    assert.equal(wizard.displayName.value, "SecondTitle");
    assert.equal(wizard.gameKey.value, "secondtitle");
    assert.equal(wizard.executablePath.value, "");
    wizard.dispose();
  });

  await check("wizard drag-drop and inspectAddGameSource auto-fill executable candidates, switch selection, and drop stale scan results", async () => {
    let dragHandler;
    const scanQueue = [];
    const wizard = load("src/components/AddGameWizard.vue", [
      "sourcePath", "executablePath", "displayName", "gameKey",
      "executableCandidates", "isDragOver", "error", "selectExecutableCandidate",
    ], {
      defineProps: () => ({}),
      onMounted: callback => callback(),
      getPendingGameSetup: async () => ({ game: null, session: null, validationOnly: false, taskId: null, taskType: null }),
      getCurrentWebview: () => ({
        onDragDropEvent: async handler => { dragHandler = handler; return () => {}; },
      }),
      inspectAddGameSource: path => {
        const req = deferred();
        scanQueue.push({ path, req });
        return req.promise;
      },
    });
    await flush();

    // 悬停高亮与离开取消高亮
    dragHandler({ payload: { type: "enter", paths: ["D:\\Games\\Old"] } });
    assert.equal(wizard.isDragOver.value, true);
    dragHandler({ payload: { type: "leave" } });
    assert.equal(wizard.isDragOver.value, false);

    // 连续两次拖放：第一次结果晚返回不得覆盖第二次
    dragHandler({ payload: { type: "drop", paths: ["D:\\Games\\Old"] } });
    dragHandler({ payload: { type: "drop", paths: ["D:\\Games\\Hollow Knight\\hollow_knight.exe"] } });
    assert.equal(scanQueue.length, 2);

    scanQueue[1].req.resolve({
      sourcePath: "D:\\Games\\Hollow Knight",
      suggestedDisplayName: "Hollow Knight",
      selectedExecutable: "D:\\Games\\Hollow Knight\\hollow_knight.exe",
      candidates: [
        { path: "D:\\Games\\Hollow Knight\\hollow_knight.exe", relativePath: "hollow_knight.exe", fileName: "hollow_knight.exe" },
        { path: "D:\\Games\\Hollow Knight\\Launcher.exe", relativePath: "Launcher.exe", fileName: "Launcher.exe" },
      ],
    });
    await flush();
    scanQueue[0].req.resolve({
      sourcePath: "D:\\Games\\Old",
      suggestedDisplayName: "Old",
      selectedExecutable: "D:\\Games\\Old\\old.exe",
      candidates: [{ path: "D:\\Games\\Old\\old.exe", relativePath: "old.exe", fileName: "old.exe" }],
    });
    await flush();

    assert.equal(wizard.sourcePath.value, "D:\\Games\\Hollow Knight");
    assert.equal(wizard.displayName.value, "Hollow Knight");
    assert.equal(wizard.gameKey.value, "hollow knight");
    assert.equal(wizard.executablePath.value, "D:\\Games\\Hollow Knight\\hollow_knight.exe");
    assert.equal(wizard.executableCandidates.value.length, 2);

    // 点选切换候选 EXE
    wizard.selectExecutableCandidate("D:\\Games\\Hollow Knight\\Launcher.exe");
    assert.equal(wizard.executablePath.value, "D:\\Games\\Hollow Knight\\Launcher.exe");
    wizard.dispose();
  });
}

async function storeCacheChecks() {
  await check("store pages remain cached beyond thirty seconds and expire after five minutes", async () => {
    let now = 1_000_000;
    let requests = 0;
    const app = load("src/App.vue", ["loadStore"], {
      Date: { now: () => now },
      listCloudGames: async () => { requests++; return { ...emptyPage, cacheTtlMs: 300000 }; },
    });
    await app.loadStore(false, 1, "");
    now += 60000;
    await app.loadStore(false, 1, "");
    assert.equal(requests, 1);
    now += 240001;
    await app.loadStore(false, 1, "");
    assert.equal(requests, 2);
    app.dispose();
  });
  await check("store page caching preserves the remaining backend lifetime", async () => {
    let now = 1_000_000;
    let requests = 0;
    const app = load("src/App.vue", ["loadStore"], {
      Date: { now: () => now },
      listCloudGames: async () => { requests++; return { ...emptyPage, cacheTtlMs: 1000 }; },
    });
    await app.loadStore(false, 1, "");
    now += 1001;
    await app.loadStore(false, 1, "");
    assert.equal(requests, 2);
    app.dispose();
  });
  await check("returning from settings reuses the store cache until authorization actually changes", async () => {
    const requests = [];
    const app = load("src/App.vue", ["loadStore", "openStore", "activePage"], {
      listCloudGames: async (_, __, ___, force) => { requests.push(force); return emptyPage; },
    });
    await app.loadStore(false, 1, "");
    app.activePage.value = "settings";
    app.openStore();
    await flush();
    assert.deepEqual(requests, [false]);
    app.dispose();
  });
  await check("manual store refresh bypasses both page and backend caches", async () => {
    const requests = [];
    const app = load("src/App.vue", ["loadStore"], {
      listCloudGames: async (_, __, ___, force) => { requests.push(force); return emptyPage; },
    });
    await app.loadStore(false, 1, "");
    await app.loadStore(false, 1, "");
    await app.loadStore(true, 1, "");
    assert.deepEqual(requests, [false, true]);
    app.dispose();
  });
  await check("account invalidation clears visible store data and rejects old pending responses", async () => {
    const response = deferred();
    let requests = 0;
    const oldPage = { ...emptyPage, games: [{ gameKey: "old-account" }], totalCount: 1 };
    const app = load("src/App.vue", ["loadStore", "handleStoreInvalidated", "cloudGames", "storeTotalCount"], {
      listCloudGames: async () => ++requests === 1 ? oldPage : response.promise,
    });
    await app.loadStore(false, 1, "");
    assert.equal(app.cloudGames.value.length, 1);
    const pending = app.loadStore(true, 1, "");
    app.handleStoreInvalidated({ reset: true });
    assert.equal(app.cloudGames.value.length, 0);
    assert.equal(app.storeTotalCount.value, 0);
    response.resolve(oldPage);
    await pending;
    assert.equal(app.cloudGames.value.length, 0);
    app.dispose();
  });
  await check("disk snapshot renders immediately while live store syncs in background", async () => {
    const live = deferred();
    const snapshotPage = { ...emptyPage, games: [{ gameKey: "snap-game", displayName: "Snapshot" }], totalCount: 1 };
    const freshPage = { ...emptyPage, games: [{ gameKey: "live-game", displayName: "Fresh" }], totalCount: 1 };
    const app = load("src/App.vue", ["loadStore", "cloudGames", "storeLoaded", "storeLoading", "storeSyncing"], {
      getCachedCloudGames: async () => snapshotPage,
      listCloudGames: () => live.promise,
    });
    const pending = app.loadStore(false, 1, "");
    await flush();
    assert.equal(app.storeLoaded.value, true);
    assert.equal(app.storeLoading.value, false);
    assert.equal(app.storeSyncing.value, true);
    assert.equal(app.cloudGames.value[0].gameKey, "snap-game");
    live.resolve(freshPage);
    await pending;
    assert.equal(app.storeSyncing.value, false);
    assert.equal(app.cloudGames.value[0].gameKey, "live-game");
    app.dispose();
  });
  await check("late disk snapshot cannot overwrite live data or survive account reset", async () => {
    const snap = deferred();
    const freshPage = { ...emptyPage, games: [{ gameKey: "live-game" }], totalCount: 1 };
    const app = load("src/App.vue", ["loadStore", "cloudGames", "storeSyncing"], {
      getCachedCloudGames: () => snap.promise,
      listCloudGames: async () => freshPage,
    });
    await app.loadStore(false, 1, "");
    snap.resolve({ ...emptyPage, games: [{ gameKey: "stale-snap" }], totalCount: 1 });
    await flush();
    assert.equal(app.cloudGames.value[0].gameKey, "live-game");
    assert.equal(app.storeSyncing.value, false);
    app.dispose();
  });
  await check("typing in store search does not flash full-screen loading during debounce", async () => {
    const app = load("src/App.vue", ["activePage", "storeSearch", "storeLoading"], {
      listCloudGames: async () => emptyPage,
    });
    app.activePage.value = "store";
    app.storeSearch.value = "zelda";
    await flush();
    assert.equal(app.storeLoading.value, false);
    app.clock.fire(280);
    await flush();
    assert.equal(app.storeLoading.value, false);
    app.dispose();
  });
}

async function exitGuardChecks() {
  await check("exit prompt describes active tasks and cancelling keeps the application open", async () => {
    const messages = [];
    let exits = 0;
    const app = load("src/App.vue", ["handleExitBlocked"], {
      confirmAction: async message => { messages.push(message); return false; },
      confirmAppExit: async () => { exits++; },
    });
    await app.handleExitBlocked({ runningCount: 0, activeTaskCount: 2 });
    assert.match(messages[0], /2 项后台任务/);
    assert.doesNotMatch(messages[0], /个游戏正在运行/);
    assert.equal(exits, 0);
    app.dispose();
  });
  await check("exit prompt combines games and tasks and ignores repeated close requests", async () => {
    const decision = deferred();
    let prompts = 0;
    let exits = 0;
    const app = load("src/App.vue", ["handleExitBlocked"], {
      confirmAction: message => {
        prompts++;
        assert.match(message, /1 个游戏正在运行/);
        assert.match(message, /3 项后台任务/);
        return decision.promise;
      },
      confirmAppExit: async () => { exits++; },
    });
    const closing = app.handleExitBlocked({ runningCount: 1, activeTaskCount: 3 });
    await app.handleExitBlocked({ runningCount: 1, activeTaskCount: 3 });
    assert.equal(prompts, 1);
    assert.equal(exits, 0);
    decision.resolve(true);
    await closing;
    assert.equal(exits, 1);
    app.dispose();
  });
}

async function node5FeedbackChecks() {
  await check("detail page clears watchedTaskId on completion so subsequent session events attach cleanly", async () => {
    const taskMap = {
      t1: { taskId: "t1", taskType: "launch_game", status: "success", progress: 100, message: "会话已结束" },
      t2: { taskId: "t2", taskType: "launch_game", status: "running", progress: 10, message: "第二场运行中" },
    };
    let currentRuntime = null;
    const requestedTaskIds = [];
    const detail = load(
      "src/components/GameDetailPage.vue",
      ["watchTask", "handleRuntimeChanged", "handleTaskChanged", "reattachRuntimeTask", "runtime", "message"],
      {
        getTask: async id => {
          requestedTaskIds.push(id);
          return taskMap[id];
        },
        getGameRuntime: async () => currentRuntime,
        getGameDetailView: async () => ({
          precheck: { canLaunch: true, bodyDirectoryExists: true, executableExists: true, saveProfileReady: true, validScopeCount: 1, issues: [] },
          versions: [],
          runtime: currentRuntime,
          bodyVersions: [],
          saveProfile: null,
        }),
        getBaiduStatus: async () => ({ authorized: false }),
        getBaiduConfig: async () => ({ configured: false }),
        useTaskFeed: () => ({ tasks: vue.ref([]), refresh: async () => {}, release() {} }),
        defineProps: () => ({ game: gameA }),
      },
    );

    await detail.watchTask("t1", gameA.gameUid);
    assert.deepEqual(requestedTaskIds, ["t1"]);

    // 旧会话 t1 即使仍残留在 runtime 中，也不能被 reattachRuntimeTask 重复接回。
    detail.runtime.value = { gameUid: gameA.gameUid, status: "running", taskId: "t1" };
    detail.reattachRuntimeTask();
    await flush();
    assert.deepEqual(requestedTaskIds, ["t1"]);

    // 新会话 t2 到达时，runtime-changed 必须接回 t2，而不是再去查早已结束的 t1。
    currentRuntime = { gameUid: gameA.gameUid, status: "running", taskId: "t2" };
    detail.handleRuntimeChanged({ gameUid: gameA.gameUid });
    await flush();
    assert.deepEqual(requestedTaskIds, ["t1", "t2"]);
    assert.equal(detail.message.value, "第二场运行中");

    // 针对 t2 的 task-changed 应能正常驱动刷新。
    taskMap.t2 = { taskId: "t2", taskType: "launch_game", status: "running", progress: 60, message: "正在提交新存档" };
    detail.handleTaskChanged({ taskId: "t2", gameUid: gameA.gameUid });
    detail.clock.fire(120);
    await flush();
    assert.equal(detail.message.value, "正在提交新存档");
    detail.dispose();
  });

  await check("detail page surfaces fast-failed auto cloud sync, shows syncing label, and reopens cloud drawer via request key", async () => {
    const tasks = vue.ref([
      { taskId: "hist-1", gameUid: gameA.gameUid, taskType: "sync_cloud_save", category: "cloud_save_sync", status: "success", progress: 100 },
    ]);
    const toasts = [];
    const detailProps = vue.reactive({ game: gameA, initialOpenCloudDrawer: false, cloudDrawerRequestKey: 0 });
    const detail = load(
      "src/components/GameDetailPage.vue",
      ["saveUploadTransfer", "cloudSaveStatusText", "cloudSaveDrawerOpen", "baiduStatus", "baiduConfig"],
      {
        useTaskFeed: () => ({ tasks, refresh: async () => {}, release() {} }),
        showToast: (msg, opts) => toasts.push({ msg, opts }),
        getGameDetailView: async () => ({
          precheck: { canLaunch: true, bodyDirectoryExists: true, executableExists: true, saveProfileReady: true, validScopeCount: 1, issues: [] },
          versions: [],
          runtime: null,
          bodyVersions: [],
          saveProfile: null,
        }),
        getBaiduStatus: async () => ({ authorized: true, expired: false, refreshError: null }),
        getBaiduConfig: async () => ({ configured: true, autoSyncSave: true, checkCloudSaveOnLaunch: true }),
        getCloudSaveOverview: async () => ({
          status: { autoSyncSave: true, localVersionCount: 1, cloudVersionCount: 1, syncState: "synced", warnings: [] },
          versions: [],
        }),
        defineProps: () => detailProps,
      },
    );
    detail.baiduStatus.value = { authorized: true, expired: false, refreshError: null };
    detail.baiduConfig.value = { configured: true, autoSyncSave: true, checkCloudSaveOnLaunch: true };

    // 1) 自动同步运行中时，状态文案直接显示「正在同步至云端...」
    tasks.value = [
      ...tasks.value,
      { taskId: "auto-run", gameUid: gameA.gameUid, taskType: "sync_cloud_save", category: "cloud_save_sync", status: "running", progress: 35, message: "正在上传存档包" },
    ];
    await flush();
    assert.equal(detail.cloudSaveStatusText(), "正在同步至云端...");

    // 2) 另一条自动同步未经过 running 直接落成 failed（例如撞锁立刻失败）
    tasks.value = [
      { taskId: "hist-1", gameUid: gameA.gameUid, taskType: "sync_cloud_save", category: "cloud_save_sync", status: "success", progress: 100 },
      { taskId: "auto-run", gameUid: gameA.gameUid, taskType: "sync_cloud_save", category: "cloud_save_sync", status: "success", progress: 100 },
      { taskId: "fast-fail", gameUid: gameA.gameUid, taskType: "sync_cloud_save", category: "cloud_save_sync", status: "failed", progress: 0, error: "该游戏已有云端同步或本体操作正在进行" },
    ];
    await flush();
    assert.equal(detail.saveUploadTransfer.failure.value, "该游戏已有云端同步或本体操作正在进行");
    assert.ok(toasts.some(entry => entry.msg.includes("该游戏已有云端同步或本体操作正在进行")));

    // 3) 同游戏详情页内再次请求打开云端抽屉（cloudDrawerRequestKey 递增）
    detail.cloudSaveDrawerOpen.value = false;
    detailProps.cloudDrawerRequestKey = 1;
    await flush();
    assert.equal(detail.cloudSaveDrawerOpen.value, true);
    detail.dispose();
  });

  await check("app unsynced indicator ignores restore failures, keeps newest-first ties, tracks syncing, and handles cold-start baseline", async () => {
    const tasks = vue.ref([]);
    const loading = vue.ref(true);
    let cloudInvalidations = 0;
    const app = load(
      "src/App.vue",
      ["games", "unsyncedGameUids", "syncingGameUids", "recentCompletedTransfer"],
      {
        useTaskFeed: () => ({ tasks, loading, refresh: async () => {}, release() {} }),
        invalidateCloudCaches: () => { cloudInvalidations++; },
      },
    );
    app.games.value = [gameA, gameB];

    // 冷启动加载历史任务：只建基线，不误刷云缓存也不弹底栏「已完成」
    tasks.value = [
      { taskId: "old-sync", gameUid: gameA.gameUid, taskType: "sync_cloud_save", category: "cloud_save_sync", status: "success", progress: 100, createdAt: "1000" },
      { taskId: "restore-fail", gameUid: gameA.gameUid, taskType: "restore_cloud_save", category: "cloud_save_sync", status: "failed", progress: 40, createdAt: "2000" },
      { taskId: "tie-success", gameUid: gameB.gameUid, taskType: "sync_cloud_save", category: "cloud_save_sync", status: "success", progress: 100, createdAt: "3000" },
      { taskId: "tie-fail", gameUid: gameB.gameUid, taskType: "sync_cloud_save", category: "cloud_save_sync", status: "failed", progress: 0, createdAt: "3000" },
    ];
    loading.value = false;
    await flush();
    assert.equal(cloudInvalidations, 0);
    assert.equal(app.recentCompletedTransfer.value, null);
    assert.equal(app.unsyncedGameUids.value.has(gameA.gameUid), false, "云端还原失败不应标成存档未同步");
    assert.equal(app.unsyncedGameUids.value.has(gameB.gameUid), false, "同时间戳按新到旧顺序应保留成功状态");

    // 活跃中的同步进入 syncingGameUids
    tasks.value = [
      { taskId: "active-sync", gameUid: gameA.gameUid, taskType: "sync_cloud_save", category: "cloud_save_sync", status: "running", progress: 50, createdAt: "4000" },
      ...tasks.value,
    ];
    await flush();
    assert.equal(app.syncingGameUids.value.has(gameA.gameUid), true);

    // 基线建立后，一条 <80ms 直接以 success 到达的自动同步仍能触发缓存失效与底栏完成提示
    tasks.value = [
      { taskId: "fast-auto-done", gameUid: gameB.gameUid, taskType: "sync_cloud_save", category: "cloud_save_sync", status: "success", progress: 100, message: "存档已同步", createdAt: "5000" },
      ...tasks.value.filter(t => t.taskId !== "active-sync"),
    ];
    await flush();
    assert.equal(app.syncingGameUids.value.has(gameA.gameUid), false);
    assert.equal(cloudInvalidations, 1);
    assert.ok(app.recentCompletedTransfer.value?.label.includes(gameB.displayName));
    app.dispose();
  });

  await check("transfer center attention filter handles interrupted tasks and batch retry deduplicates same-game cloud save retries", async () => {
    const tasks = vue.ref([
      {
        taskId: "a-old",
        gameUid: gameA.gameUid,
        taskType: "sync_cloud_save",
        category: "cloud_save_sync",
        status: "interrupted",
        progress: 20,
        createdAt: "1000",
        retry: { operation: "sync_cloud_save", gameUid: gameA.gameUid, versionId: "v1" },
      },
      {
        taskId: "a-new",
        gameUid: gameA.gameUid,
        taskType: "sync_cloud_save",
        category: "cloud_save_sync",
        status: "interrupted",
        progress: 30,
        createdAt: "2000",
        retry: { operation: "sync_cloud_save", gameUid: gameA.gameUid, versionId: "v2" },
      },
      {
        taskId: "b-only",
        gameUid: gameB.gameUid,
        taskType: "sync_cloud_save",
        category: "cloud_save_sync",
        status: "interrupted",
        progress: 10,
        createdAt: "1500",
        retry: { operation: "sync_cloud_save", gameUid: gameB.gameUid, versionId: "vb1" },
      },
    ]);
    const submitted = [];
    const deleted = [];
    const center = load(
      "src/components/TransferCenter.vue",
      ["statusFilter", "focusAttentionTasks", "retryAllFailed", "actionNotice"],
      {
        useTaskFeed: () => ({ tasks, loading: vue.ref(false), error: vue.ref(""), refresh: async () => {}, release() {} }),
        confirmAction: async () => true,
        startUploadSaveVersionTask: async (gameUid, versionId) => {
          submitted.push([gameUid, versionId]);
          return `retry-${gameUid}-${versionId}`;
        },
        deleteTasks: async ids => { deleted.push(...ids); return ids.length; },
        showToast: () => {},
        defineProps: () => ({ games: [gameA, gameB], cloudGames: [] }),
        taskPolicyOf: () => ({ visible: true, cancellable: true, badge: true, label: "云存档同步", cancelHint: "" }),
        CloudUpload: {}, CloudDownload: {}, Trash2: {}, RefreshCw: {}, History: {}, Play: {},
      },
    );

    // 只有 interrupted 没有 failed 时，点击「需关注」应切到 interrupted 而不是空列表 failed
    center.focusAttentionTasks();
    assert.equal(center.statusFilter.value, "interrupted");

    // 批量重试同一游戏的多条失败云同步时，仅提交最新一条（gameA 的 v2）与 gameB 的 vb1
    await center.retryAllFailed();
    assert.deepEqual(submitted, [
      [gameA.gameUid, "v2"],
      [gameB.gameUid, "vb1"],
    ]);
    assert.deepEqual(deleted, ["a-new", "b-only"]);
    assert.match(center.actionNotice.value, /已跳过 1 条同游戏旧同步记录/);
    center.dispose();
  });
}

const watchdog = setTimeout(() => { console.error("State regression timed out"); process.exit(1); }, 15000);
(async () => {
  await taskFeedChecks();
  await overviewChecks();
  await cloudOperationChecks();
  await navigationChecks();
  await searchAndPaginationChecks();
  await optionalSaveProtectionChecks();
  await addGameWizardChecks();
  await exitGuardChecks();
  await storeCacheChecks();
  await node5FeedbackChecks();
  console.log(JSON.stringify({ passed: passed.length, tests: passed }));
})().catch(error => { console.error(error); process.exitCode = 1; }).finally(() => clearTimeout(watchdog));
