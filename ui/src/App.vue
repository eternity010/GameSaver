<script setup lang="ts">
import type { UnlistenFn } from "@tauri-apps/api/event";
import { onMounted, onUnmounted } from "vue";
import { APP_EVENTS, onAppEvent } from "./api/events";
import AddOrScanDialog from "./features/onboarding/AddOrScanDialog.vue";
import GlobalDropOverlay from "./features/onboarding/GlobalDropOverlay.vue";
import LibraryOverview from "./features/onboarding/LibraryOverview.vue";
import SettingsPage from "./features/settings/SettingsPage.vue";
import DaemonStatusBar from "./features/shell/DaemonStatusBar.vue";
import GameRail from "./features/shell/GameRail.vue";
import ToastHost from "./features/shell/ToastHost.vue";
import TopBar from "./features/shell/TopBar.vue";
import SyncCenterPage from "./features/sync/SyncCenterPage.vue";
import CoverPickerDialog from "./features/workbench/CoverPickerDialog.vue";
import GameWorkbench from "./features/workbench/GameWorkbench.vue";
import { useBodyStore } from "./stores/bodyStore";
import { useLibraryStore } from "./stores/library";
import { useNotificationsStore } from "./stores/notifications";
import { useSessionStore } from "./stores/session";
import { useSettingsStore } from "./stores/settings";
import { useSyncStore } from "./stores/sync";
import { useToastStore } from "./stores/toast";
import { useVaultStore } from "./stores/vault";

const bodyStore = useBodyStore();
const library = useLibraryStore();
const notifications = useNotificationsStore();
const session = useSessionStore();
const vault = useVaultStore();
const sync = useSyncStore();
const settings = useSettingsStore();
const toast = useToastStore();

const unlisteners: UnlistenFn[] = [];

onMounted(async () => {
  await Promise.all([
    library.loadGames().catch(() => {}),
    session.refresh().catch(() => {}),
    sync.loadRemotes().catch(() => {}),
    settings.load().catch(() => {}),
    notifications.hydrateBodyTransfers().catch(() => {}),
  ]);

  // 已连接可用云端远端时：秒级回填本地本体缓存，并在后台静默水合云端新增游戏至「游戏库 → 未安装」
  const primaryRemote = sync.primaryRemote;
  if (primaryRemote && (!primaryRemote.e2eEnabled || primaryRemote.e2eUnlocked)) {
    void bodyStore.hydrateFromDiskCache(primaryRemote.remoteId);
    void bodyStore
      .hydrateCloudLibrary(primaryRemote.remoteId, { forceRefreshBodies: false })
      .then(async (rep) => {
        if (rep.newlyRegistered > 0 || rep.steamAutoMatched > 0 || rep.rulesImported > 0) {
          await library.loadGames();
          if (rep.newlyRegistered > 0) {
            toast.flash(
              `已从云端自动同步 ${rep.newlyRegistered} 款游戏到「游戏库 → 未安装」`,
              "info",
            );
          }
        }
      })
      .catch(() => {});
  }

  unlisteners.push(
    await onAppEvent(APP_EVENTS.DAEMON_STATUS_CHANGED, (p) => session.applyDaemonStatus(p)),
    await onAppEvent(APP_EVENTS.SESSION_STARTED, (p) => session.applySessionStarted(p)),
    await onAppEvent(APP_EVENTS.SESSION_HOT_SNAPSHOT, (p) => {
      session.applyHotSnapshot(p);
      if (vault.loadedGameId === p.gameId) void vault.loadWorkbench(p.gameId);
    }),
    await onAppEvent(APP_EVENTS.SESSION_EXITED, (p) => {
      session.applySessionExited(p);
      if (p.exitError) {
        toast.push(`游戏已退出，但自动提交快照失败：${p.exitError}`, "warn", 6000);
      }
      void library.loadGames();
      if (vault.loadedGameId === p.gameId) void vault.loadWorkbench(p.gameId);
    }),
    await onAppEvent(APP_EVENTS.RULE_SUGGESTION_READY, (p) => {
      library.bumpSuggestion(p.gameId);
      toast.push(`发现新的 L3 存档路径建议（置信度 ${p.confidence}%）`, "info");
      if (vault.loadedGameId === p.gameId) void vault.loadWorkbench(p.gameId);
    }),
    await onAppEvent(APP_EVENTS.VAULT_WORKSPACE_CHANGED, (p) => {
      void library.loadGames();
      if (vault.loadedGameId === p.gameId) void vault.loadWorkbench(p.gameId);
    }),
    await onAppEvent(APP_EVENTS.SYNC_TRANSFER_PROGRESS, (p) => {
      notifications.applyTransferProgress(p);
      if (p.status === "done" || p.status === "error" || p.status === "cancelled") {
        sync.clearTransferStage(p.gameId);
      } else {
        sync.setTransferStage(p.gameId, p.stage);
      }
      if (p.kind === "save_sync") {
        if (p.status === "done" && p.stage.startsWith("自动云同步：")) {
          toast.push(`${p.gameName ?? p.gameId} · ${p.stage}`, "success");
        } else if (p.status === "error" && p.stage.startsWith("退出自动云同步失败")) {
          toast.push(`${p.gameName ?? p.gameId} · ${p.stage}`, "warn", 6000);
        }
      }
      session.pushFeed(
        p.gameId,
        p.stage,
        p.status === "error" ? "warn" : p.status === "done" ? "guard" : "live",
      );
    }),
    await onAppEvent(APP_EVENTS.SYNC_CONFLICT_DETECTED, (p) => {
      library.markConflict(p.gameId, true);
      toast.push(`检测到云端存档冲突分支：${p.conflictBranch}`, "warn");
      session.pushFeed(p.gameId, `检测到云端冲突分支 ${p.conflictBranch}`, "warn");
      if (vault.loadedGameId === p.gameId) void vault.loadWorkbench(p.gameId);
    }),
    await onAppEvent(APP_EVENTS.SYNC_COMPLETED, (p) => {
      sync.clearTransferStage(p.gameId);
      sync.clearLastFeedback(p.gameId);
      notifications.markGameTasksCompleted(p.gameId, "save_sync", "云端同步已完成");
      session.pushFeed(p.gameId, "云端同步已完成", "guard");
      void library.loadGames();
      if (vault.loadedGameId === p.gameId) void vault.loadWorkbench(p.gameId);
    }),
    await onAppEvent(APP_EVENTS.COVER_CAPTURE_READY, (p) => {
      library.handleCoverCaptureReady(p);
      toast.push("已截取游戏窗口画面，请在裁剪器中框选封面后确认保存", "info");
    }),
    await onAppEvent(APP_EVENTS.COVER_CAPTURE_FAILED, (p) => {
      library.handleCoverCaptureFailed(p);
      toast.push(p.message, "warn", 5000);
    }),
    await onAppEvent(APP_EVENTS.COVER_UPDATED, (p) => {
      bodyStore.applyCoverUpdated(p.gameId, p.cover);
      library.setCachedCover(p.gameId, p.cover);
    }),
  );
});

onUnmounted(() => {
  while (unlisteners.length) {
    const fn = unlisteners.pop();
    fn?.();
  }
});
</script>

<template>
  <div class="flex h-screen w-screen flex-col overflow-hidden bg-canvas text-slate-100">
    <TopBar />

    <div class="flex min-h-0 flex-1 overflow-hidden">
      <GameRail v-if="library.activeView === 'library'" />

      <main class="flex min-w-0 flex-1 flex-col overflow-hidden">
        <template v-if="library.activeView === 'library'">
          <GameWorkbench v-if="library.selectedGameId" />
          <LibraryOverview v-else />
        </template>
        <SyncCenterPage v-else-if="library.activeView === 'sync'" />
        <SettingsPage v-else />
      </main>
    </div>

    <DaemonStatusBar />
    <AddOrScanDialog />
    <CoverPickerDialog />
    <GlobalDropOverlay />
    <ToastHost />
  </div>
</template>
