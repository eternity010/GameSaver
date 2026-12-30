import { defineStore } from "pinia";
import { ref, computed, watch } from "vue";
import { useVaultStore } from "./vault";
import {
  syncBindRemoteGame,
  syncDeleteRemote,
  syncGetConflictComparison,
  syncInspectGame,
  syncListRemoteCatalog,
  syncListRemotes,
  syncPublishCatalog,
  syncResetRemoteRepo,
  syncResolveConflict,
  syncRunGame,
  syncSaveRemote,
  syncTestRemote,
  syncUnlockE2e,
} from "../api/commands";
import type {
  ConflictComparisonView,
  ConflictResolutionChoice,
  DagRelation,
  PreLaunchSyncSummary,
  RemoteCatalogItemView,
  RemoteConfigInput,
  RemoteHealthView,
  SyncExecutionOutcome,
  SyncRemoteSummary,
  SyncStatusReport,
} from "../api/types";

export interface SyncFeedbackRecord {
  text: string;
  tone: "success" | "info" | "warn";
  ts: number;
  branchName: string;
  headSnapshotId: string | null;
}

function resolveOutcomeHeadId(
  outcome: SyncExecutionOutcome,
  fallbackHeadId: string | null,
): string | null {
  if (typeof outcome === "object" && outcome !== null) {
    if ("Pushed" in outcome) return outcome.Pushed.tip_snapshot_id;
    if ("PulledFastForward" in outcome) return outcome.PulledFastForward.tip_snapshot_id;
    if ("ConflictPreserved" in outcome) return outcome.ConflictPreserved.local_tip;
  }
  return fallbackHeadId;
}

export function formatSyncOutcome(
  outcome: SyncExecutionOutcome,
  remoteName: string,
): { text: string; tone: "success" | "info" | "warn" } {
  if (outcome === "UpToDate") {
    return { text: `云端「${remoteName}」与本地完全一致，已是最新`, tone: "info" };
  }
  if (typeof outcome === "object" && outcome !== null) {
    if ("Pushed" in outcome) {
      const p = outcome.Pushed;
      return {
        text: `已推送至「${remoteName}」：上传 ${p.uploaded_packs} 个打包分片、${p.uploaded_objects} 个对象、${p.uploaded_manifests} 份清单`,
        tone: "success",
      };
    }
    if ("PulledFastForward" in outcome) {
      const p = outcome.PulledFastForward;
      return {
        text: `已从「${remoteName}」拉取最新进度（下载 ${p.downloaded_objects} 个对象${p.workspace_updated ? "，已恢复到工作区" : ""}）`,
        tone: "success",
      };
    }
    if ("ConflictPreserved" in outcome) {
      return {
        text: `检测到多机分叉冲突，已保留远端分支：${outcome.ConflictPreserved.conflict_branches.join(", ")}`,
        tone: "warn",
      };
    }
  }
  return { text: `已完成与「${remoteName}」同步`, tone: "success" };
}

export function formatDagRelation(
  relation: DagRelation,
  remoteName: string,
): { text: string; tone: "success" | "info" | "warn" } {
  if (relation === "UpToDate") {
    return { text: `检查完成：云端「${remoteName}」已是最新`, tone: "success" };
  }
  if (typeof relation === "object" && relation !== null) {
    if ("Ahead" in relation) {
      return {
        text: `本地领先云端「${remoteName}」${relation.Ahead.missing_remote_snapshots.length} 个快照，可点击同步上传`,
        tone: "info",
      };
    }
    if ("Behind" in relation) {
      return {
        text: `云端「${remoteName}」有来自 ${relation.Behind.from_device} 的新进度，可点击同步拉取`,
        tone: "warn",
      };
    }
    if ("Diverged" in relation) {
      return {
        text: `本机与云端「${remoteName}」存在分叉修改，请同步后进入双边冲突裁决`,
        tone: "warn",
      };
    }
  }
  return { text: `已完成云端状态检查`, tone: "info" };
}

export function formatPreLaunchSyncToast(
  summary?: PreLaunchSyncSummary | null,
): { text: string; tone: "success" | "info" | "warn" } | null {
  if (!summary) return null;
  if (summary.status === "pulled") {
    const dev = summary.fromDevice ? `（来自 ${summary.fromDevice}）` : "";
    return {
      text: `启动前已自动同步云端最新存档${dev}，直接续玩最新进度`,
      tone: "success",
    };
  }
  if (summary.status === "offline_skipped" && summary.message) {
    return { text: summary.message, tone: "warn" };
  }
  return null;
}

export interface ConflictModalTarget {
  remoteId: string;
  gameId: string;
  localBranch: string;
  conflictBranch: string;
}

export const useSyncStore = defineStore("sync", () => {
  const remotes = ref<SyncRemoteSummary[]>([]);
  const selectedRemoteId = ref<string | null>(null);
  const statusByGame = ref<Record<string, SyncStatusReport>>({});
  const syncingGameIds = ref<Set<string>>(new Set());
  const inspectingGameIds = ref<Set<string>>(new Set());
  const activeStageByGame = ref<Record<string, string>>({});
  const lastFeedbackByGame = ref<Record<string, SyncFeedbackRecord>>({});

  const conflictTarget = ref<ConflictModalTarget | null>(null);
  const conflictComparison = ref<ConflictComparisonView | null>(null);
  const lastRecoveryKey = ref<string | null>(null);
  const healthByRemote = ref<Record<string, RemoteHealthView>>({});
  const remoteCatalog = ref<RemoteCatalogItemView[]>([]);
  const catalogLoading = ref(false);
  const catalogPublishing = ref(false);
  let catalogGeneration = 0;
  let conflictLoadGen = 0;
  const silentInspectGenByGame: Record<string, number> = {};

  watch(selectedRemoteId, () => {
    catalogGeneration += 1;
    remoteCatalog.value = [];
    catalogLoading.value = false;
  });

  const primaryRemote = computed(
    () =>
      remotes.value.find((r) => r.remoteId === selectedRemoteId.value) ??
      remotes.value.find((r) => r.enabled) ??
      null,
  );

  async function loadRemotes() {
    remotes.value = await syncListRemotes();
    if (
      selectedRemoteId.value &&
      !remotes.value.some((r) => r.remoteId === selectedRemoteId.value)
    ) {
      selectedRemoteId.value = null;
    }
    if (!selectedRemoteId.value && remotes.value.length > 0) {
      selectedRemoteId.value = remotes.value[0].remoteId;
    }
  }

  async function saveRemote(input: RemoteConfigInput) {
    const saved = await syncSaveRemote(input);
    await loadRemotes();
    selectedRemoteId.value = saved.remoteId;
    return saved;
  }

  async function deleteRemote(remoteId: string) {
    await syncDeleteRemote(remoteId);
    const nextHealth = { ...healthByRemote.value };
    delete nextHealth[remoteId];
    healthByRemote.value = nextHealth;
    await loadRemotes();
  }

  async function testRemote(remoteId: string) {
    const res = await syncTestRemote(remoteId);
    healthByRemote.value = { ...healthByRemote.value, [remoteId]: res };
    return res;
  }

  async function resetRemoteRepo(remoteId: string) {
    await syncResetRemoteRepo(remoteId);
    await loadRemotes();
    return testRemote(remoteId);
  }

  async function unlockE2e(remoteId: string, passphrase: string) {
    const res = await syncUnlockE2e(remoteId, passphrase);
    if (res.recoveryKey) {
      lastRecoveryKey.value = res.recoveryKey;
    }
    await loadRemotes();
    return res;
  }

  function setTransferStage(gameId: string, stage: string) {
    activeStageByGame.value = { ...activeStageByGame.value, [gameId]: stage };
  }

  function clearTransferStage(gameId: string) {
    if (!(gameId in activeStageByGame.value)) return;
    const next = { ...activeStageByGame.value };
    delete next[gameId];
    activeStageByGame.value = next;
  }

  function setLastFeedback(
    gameId: string,
    text: string,
    tone: SyncFeedbackRecord["tone"],
    branchName: string,
    headSnapshotId: string | null,
  ) {
    lastFeedbackByGame.value = {
      ...lastFeedbackByGame.value,
      [gameId]: { text, tone, ts: Date.now(), branchName, headSnapshotId },
    };
  }

  function clearLastFeedback(gameId: string) {
    if (!(gameId in lastFeedbackByGame.value)) return;
    const next = { ...lastFeedbackByGame.value };
    delete next[gameId];
    lastFeedbackByGame.value = next;
  }

  async function inspectGame(remoteId: string, gameId: string, branch: string) {
    const s = new Set(inspectingGameIds.value);
    s.add(gameId);
    inspectingGameIds.value = s;
    try {
      const rep = await syncInspectGame(remoteId, gameId, branch);
      if (rep.device_names) {
        useVaultStore().mergeDeviceNames(rep.device_names);
      }
      statusByGame.value = { ...statusByGame.value, [gameId]: rep };
      const remoteName = remotes.value.find((r) => r.remoteId === remoteId)?.name ?? remoteId;
      const summary = formatDagRelation(rep.relation, remoteName);
      setLastFeedback(
        gameId,
        summary.text,
        summary.tone,
        rep.branch_name || branch,
        rep.local_tip ?? null,
      );
      return rep;
    } finally {
      const done = new Set(inspectingGameIds.value);
      done.delete(gameId);
      inspectingGameIds.value = done;
    }
  }

  async function silentInspectGame(remoteId: string, gameId: string, branch: string) {
    if (syncingGameIds.value.has(gameId) || inspectingGameIds.value.has(gameId)) return null;
    const gen = (silentInspectGenByGame[gameId] ?? 0) + 1;
    silentInspectGenByGame[gameId] = gen;
    try {
      const rep = await syncInspectGame(remoteId, gameId, branch);
      if (silentInspectGenByGame[gameId] !== gen) return null;
      if (rep.device_names) {
        useVaultStore().mergeDeviceNames(rep.device_names);
      }
      statusByGame.value = { ...statusByGame.value, [gameId]: rep };
      return rep;
    } catch {
      return null;
    }
  }

  async function runSync(
    remoteId: string,
    gameId: string,
    branch: string,
    currentHeadId: string | null = null,
  ) {
    const s = new Set(syncingGameIds.value);
    s.add(gameId);
    syncingGameIds.value = s;
    setTransferStage(gameId, "正在连接云端并同步...");
    try {
      const report = await syncRunGame(remoteId, gameId, branch);
      const remoteName = remotes.value.find((r) => r.remoteId === remoteId)?.name ?? remoteId;
      const summary = formatSyncOutcome(report.outcome, remoteName);
      const resolvedHead = resolveOutcomeHeadId(report.outcome, currentHeadId);
      setLastFeedback(gameId, summary.text, summary.tone, report.branch_name || branch, resolvedHead);
      if (
        report.outcome === "UpToDate" ||
        (typeof report.outcome === "object" &&
          ("Pushed" in report.outcome || "PulledFastForward" in report.outcome))
      ) {
        statusByGame.value = {
          ...statusByGame.value,
          [gameId]: {
            game_id: gameId,
            branch_name: report.branch_name || branch,
            local_tip: resolvedHead,
            relation: "UpToDate",
          },
        };
      }
      return report;
    } finally {
      const done = new Set(syncingGameIds.value);
      done.delete(gameId);
      syncingGameIds.value = done;
      clearTransferStage(gameId);
    }
  }

  async function openConflict(target: ConflictModalTarget) {
    const gen = ++conflictLoadGen;
    conflictTarget.value = target;
    conflictComparison.value = null;
    try {
      const comparison = await syncGetConflictComparison(
        target.remoteId,
        target.gameId,
        target.localBranch,
        target.conflictBranch,
      );
      if (gen !== conflictLoadGen) return;
      conflictComparison.value = comparison;
    } catch (err) {
      if (gen === conflictLoadGen) {
        conflictTarget.value = null;
      }
      throw err;
    }
  }

  async function resolveActiveConflict(choice: ConflictResolutionChoice) {
    if (!conflictTarget.value) return null;
    const t = conflictTarget.value;
    const res = await syncResolveConflict(
      t.remoteId,
      t.gameId,
      t.localBranch,
      t.conflictBranch,
      choice,
    );
    conflictTarget.value = null;
    conflictComparison.value = null;
    return res;
  }

  async function publishCatalog(remoteId: string) {
    catalogPublishing.value = true;
    try {
      return await syncPublishCatalog(remoteId);
    } finally {
      catalogPublishing.value = false;
    }
  }

  async function loadRemoteCatalog(remoteId: string) {
    const gen = ++catalogGeneration;
    catalogLoading.value = true;
    try {
      const list = await syncListRemoteCatalog(remoteId);
      if (gen !== catalogGeneration) return remoteCatalog.value;
      remoteCatalog.value = list;
      return list;
    } finally {
      if (gen === catalogGeneration) {
        catalogLoading.value = false;
      }
    }
  }

  async function bindRemoteGame(
    remoteId: string,
    remoteGameId: string,
    opts?: { localTargetPath?: string | null; applyRule?: boolean; restoreSaves?: boolean },
  ) {
    const report = await syncBindRemoteGame(remoteId, remoteGameId, opts);
    await loadRemoteCatalog(remoteId).catch(() => {});
    return report;
  }

  function closeConflict() {
    conflictTarget.value = null;
    conflictComparison.value = null;
  }

  return {
    remotes,
    selectedRemoteId,
    primaryRemote,
    statusByGame,
    syncingGameIds,
    inspectingGameIds,
    activeStageByGame,
    lastFeedbackByGame,
    conflictTarget,
    conflictComparison,
    lastRecoveryKey,
    healthByRemote,
    remoteCatalog,
    catalogLoading,
    catalogPublishing,
    setTransferStage,
    clearTransferStage,
    setLastFeedback,
    clearLastFeedback,
    loadRemotes,
    saveRemote,
    deleteRemote,
    testRemote,
    resetRemoteRepo,
    unlockE2e,
    inspectGame,
    silentInspectGame,
    runSync,
    publishCatalog,
    loadRemoteCatalog,
    bindRemoteGame,
    openConflict,
    resolveActiveConflict,
    closeConflict,
  };
});
