import { defineStore } from "pinia";
import { ref } from "vue";
import {
  daemonGetStatus,
  daemonReconnect,
  sessionForceStop,
  sessionLaunchGame,
  sessionListActive,
} from "../api/commands";
import type { ActiveSessionView, DaemonStatusView, LaunchOutcome } from "../api/types";

export interface LiveActivityItem {
  id: string;
  gameId: string;
  message: string;
  ts: number;
  tone: "guard" | "live" | "warn";
}

export const useSessionStore = defineStore("session", () => {
  const daemon = ref<DaemonStatusView>({
    status: "disconnected",
    version: null,
    rssBytes: 0,
    ioProvidersActive: false,
    verifiedUserSid: null,
  });
  const activeSessions = ref<Record<string, ActiveSessionView>>({});
  const recentFeed = ref<LiveActivityItem[]>([]);

  async function refresh() {
    const [status, sessions] = await Promise.all([
      daemonGetStatus().catch(() => daemon.value),
      sessionListActive().catch(() => [] as ActiveSessionView[]),
    ]);
    daemon.value = status;
    const map: Record<string, ActiveSessionView> = {};
    for (const s of sessions) {
      map[s.game_id] = s;
    }
    activeSessions.value = map;
  }

  async function reconnect() {
    daemon.value = { ...daemon.value, status: "reconnecting" };
    daemon.value = await daemonReconnect();
  }

  async function launchGame(gameId: string, bypassConflictCheck = false): Promise<LaunchOutcome> {
    return sessionLaunchGame(gameId, bypassConflictCheck);
  }

  async function forceStopSession(gameId: string): Promise<boolean> {
    const stopped = await sessionForceStop(gameId);
    const next = { ...activeSessions.value };
    delete next[gameId];
    activeSessions.value = next;
    await refresh();
    return stopped;
  }

  function applyDaemonStatus(next: DaemonStatusView) {
    daemon.value = next;
  }

  function applySessionStarted(payload: {
    sessionId: string;
    gameId: string;
    pid: number;
    mode: "GuardAndAdapt" | "FullLearning";
    launchedExternally?: boolean;
  }) {
    activeSessions.value = {
      ...activeSessions.value,
      [payload.gameId]: {
        session_id: payload.sessionId,
        game_id: payload.gameId,
        root_pid: payload.pid,
        mode: payload.mode,
        started_at_ms: Date.now(),
        last_autosave_at_ms: null,
        autosave_count: 0,
      },
    };
    if (payload.mode === "FullLearning") {
      pushFeed(
        payload.gameId,
        "已进入 L2 存档学习模式：请正常存盘后退出以自动生成路径建议",
        "live",
      );
      return;
    }
    pushFeed(
      payload.gameId,
      payload.launchedExternally ? "检测到外部启动，已自动接管守护" : "游戏已启动并进入实时守护",
      "guard",
    );
  }

  function applyHotSnapshot(payload: { gameId: string; createdAt: number; storedBytes: number }) {
    const cur = activeSessions.value[payload.gameId];
    if (cur) {
      activeSessions.value = {
        ...activeSessions.value,
        [payload.gameId]: {
          ...cur,
          last_autosave_at_ms: payload.createdAt * 1000,
          autosave_count: cur.autosave_count + 1,
        },
      };
    }
    pushFeed(payload.gameId, "游戏中已自动热备 (autosave)", "live");
  }

  function applySessionExited(payload: {
    gameId: string;
    exitSnapshotId?: string | null;
    exitError?: string | null;
    learningEmpty?: boolean;
    trackedPidCount?: number;
    filteredNoiseCount?: number;
  }) {
    const next = { ...activeSessions.value };
    delete next[payload.gameId];
    activeSessions.value = next;
    if (payload.exitError) {
      pushFeed(payload.gameId, `游戏已退出，但提交退出快照失败：${payload.exitError}`, "warn");
      return;
    }
    if (payload.learningEmpty) {
      const pids = payload.trackedPidCount ?? 1;
      const noise = payload.filteredNoiseCount ?? 0;
      pushFeed(
        payload.gameId,
        `首玩学习结束但未识别到有效存档（追踪 ${pids} 个进程、过滤 ${noise} 项噪音），可再次存盘学习或手动指定存档目录`,
        "warn",
      );
      return;
    }
    pushFeed(
      payload.gameId,
      payload.exitSnapshotId ? "游戏退出并已提交正式快照" : "游戏已退出（存档无变化）",
      "guard",
    );
  }

  function pushFeed(gameId: string, message: string, tone: "guard" | "live" | "warn") {
    recentFeed.value = [
      { id: `${Date.now()}-${Math.random()}`, gameId, message, ts: Date.now(), tone },
      ...recentFeed.value,
    ].slice(0, 20);
  }

  function isGameRunning(gameId: string): boolean {
    return Boolean(activeSessions.value[gameId]);
  }

  return {
    daemon,
    activeSessions,
    recentFeed,
    refresh,
    reconnect,
    launchGame,
    forceStopSession,
    applyDaemonStatus,
    applySessionStarted,
    applyHotSnapshot,
    applySessionExited,
    pushFeed,
    isGameRunning,
  };
});
