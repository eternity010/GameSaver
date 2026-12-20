import { defineStore } from "pinia";
import { ref, computed } from "vue";
import {
  syncDeleteRemote,
  syncGetConflictComparison,
  syncInspectGame,
  syncListRemotes,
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
  RemoteConfigInput,
  RemoteHealthView,
  SyncRemoteSummary,
  SyncStatusReport,
} from "../api/types";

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

  const conflictTarget = ref<ConflictModalTarget | null>(null);
  const conflictComparison = ref<ConflictComparisonView | null>(null);
  const lastRecoveryKey = ref<string | null>(null);
  const healthByRemote = ref<Record<string, RemoteHealthView>>({});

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

  async function inspectGame(remoteId: string, gameId: string, branch: string) {
    const rep = await syncInspectGame(remoteId, gameId, branch);
    statusByGame.value = { ...statusByGame.value, [gameId]: rep };
    return rep;
  }

  async function runSync(remoteId: string, gameId: string, branch: string) {
    const s = new Set(syncingGameIds.value);
    s.add(gameId);
    syncingGameIds.value = s;
    try {
      const report = await syncRunGame(remoteId, gameId, branch);
      return report;
    } finally {
      const done = new Set(syncingGameIds.value);
      done.delete(gameId);
      syncingGameIds.value = done;
    }
  }

  async function openConflict(target: ConflictModalTarget) {
    conflictTarget.value = target;
    conflictComparison.value = await syncGetConflictComparison(
      target.remoteId,
      target.gameId,
      target.localBranch,
      target.conflictBranch,
    );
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
    conflictTarget,
    conflictComparison,
    lastRecoveryKey,
    healthByRemote,
    loadRemotes,
    saveRemote,
    deleteRemote,
    testRemote,
    resetRemoteRepo,
    unlockE2e,
    inspectGame,
    runSync,
    openConflict,
    resolveActiveConflict,
    closeConflict,
  };
});
