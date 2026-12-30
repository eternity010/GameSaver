import { defineStore } from "pinia";
import { ref } from "vue";
import {
  vaultApplyRule,
  vaultCommitSnapshot,
  vaultCreateBranch,
  vaultDiffSnapshots,
  vaultDismissSuggestion,
  vaultExportLudusaviYaml,
  vaultGetSnapshotDetail,
  vaultGetWorkbench,
  vaultListSnapshots,
  vaultRestoreSnapshot,
  vaultSaveManualRule,
  vaultSetSteamIdOverride,
  vaultSwitchBranch,
  vaultVerifyAndGc,
} from "../api/commands";
import type {
  BranchInfo,
  BranchSyncSummary,
  GameRecord,
  InstalledBodyMeta,
  RuleSuggestionRecord,
  SaveRuleDocument,
  ScopeRule,
  SnapshotDetailView,
  SnapshotDiff,
  SnapshotSummary,
  WorkspaceDiff,
} from "../api/types";

export const useVaultStore = defineStore("vault", () => {
  const loadedGameId = ref<string | null>(null);
  const loadGeneration = ref(0);
  const loading = ref(false);

  const game = ref<GameRecord | null>(null);
  const localBodyPresent = ref(true);
  const installedBodyMeta = ref<InstalledBodyMeta | null>(null);
  const activeRule = ref<SaveRuleDocument | null>(null);
  const pendingSuggestions = ref<RuleSuggestionRecord[]>([]);
  const branches = ref<BranchInfo[]>([]);
  const snapshots = ref<SnapshotSummary[]>([]);
  const workspaceDiff = ref<WorkspaceDiff | null>(null);
  const syncRefs = ref<BranchSyncSummary[]>([]);
  const deviceNames = ref<Record<string, string>>({});
  const busyGameIds = ref<Set<string>>(new Set());

  const diffDrawerOpen = ref(false);
  const diffResult = ref<SnapshotDiff | null>(null);
  const diffLabel = ref("");
  let diffGeneration = 0;

  const contentDrawerOpen = ref(false);
  const snapshotDetail = ref<SnapshotDetailView | null>(null);
  const snapshotDetailLabel = ref("");
  let detailGeneration = 0;

  const suggestionSheetOpen = ref(false);
  const ruleEditorOpen = ref(false);

  async function loadWorkbench(gameId: string) {
    const gen = ++loadGeneration.value;
    loading.value = true;
    try {
      const bundle = await vaultGetWorkbench(gameId);
      // 竞态防串台：快速切换游戏时丢弃迟到的旧游戏响应
      if (gen !== loadGeneration.value) return;
      loadedGameId.value = gameId;
      game.value = bundle.game;
      localBodyPresent.value = bundle.localBodyPresent ?? true;
      installedBodyMeta.value = bundle.installedBodyMeta ?? null;
      activeRule.value = bundle.activeRule;
      pendingSuggestions.value = bundle.pendingSuggestions;
      branches.value = bundle.branches;
      snapshots.value = bundle.snapshots;
      workspaceDiff.value = bundle.workspaceDiff;
      syncRefs.value = bundle.syncRefs ?? [];
      if (bundle.deviceNames) {
        deviceNames.value = { ...deviceNames.value, ...bundle.deviceNames };
      }
    } catch (err) {
      if (gen === loadGeneration.value) {
        loadedGameId.value = null;
        game.value = null;
        localBodyPresent.value = true;
        installedBodyMeta.value = null;
        activeRule.value = null;
        pendingSuggestions.value = [];
        branches.value = [];
        snapshots.value = [];
        workspaceDiff.value = null;
        syncRefs.value = [];
      }
      throw err;
    } finally {
      if (gen === loadGeneration.value) {
        loading.value = false;
      }
    }
  }

  async function withBusy<T>(gameId: string, fn: () => Promise<T>): Promise<T> {
    if (busyGameIds.value.has(gameId)) {
      throw new Error("当前游戏正在执行存档操作，请稍候");
    }
    const next = new Set(busyGameIds.value);
    next.add(gameId);
    busyGameIds.value = next;
    try {
      return await fn();
    } finally {
      const done = new Set(busyGameIds.value);
      done.delete(gameId);
      busyGameIds.value = done;
    }
  }

  async function commitManual(gameId: string, note?: string, pin = false) {
    return withBusy(gameId, async () => {
      const snap = await vaultCommitSnapshot(gameId, { note, pin, force: false });
      if (loadedGameId.value === gameId) {
        await loadWorkbench(gameId);
      }
      return snap;
    });
  }

  async function createBranch(gameId: string, name: string, fromSnapshotId?: string) {
    return withBusy(gameId, async () => {
      await vaultCreateBranch(gameId, name, fromSnapshotId);
      if (loadedGameId.value === gameId) {
        await loadWorkbench(gameId);
      }
    });
  }

  async function switchBranch(gameId: string, targetBranch: string) {
    return withBusy(gameId, async () => {
      const report = await vaultSwitchBranch(gameId, targetBranch);
      if (loadedGameId.value === gameId) {
        await loadWorkbench(gameId);
      }
      return report;
    });
  }

  async function restoreSnapshot(gameId: string, snapshotId: string) {
    return withBusy(gameId, async () => {
      const report = await vaultRestoreSnapshot(gameId, snapshotId);
      if (loadedGameId.value === gameId) {
        await loadWorkbench(gameId);
      }
      return report;
    });
  }

  async function openSnapshotDiff(fromId: string, toId: string, label: string) {
    const gen = ++diffGeneration;
    const res = await vaultDiffSnapshots(fromId, toId);
    if (gen !== diffGeneration) return;
    diffLabel.value = label;
    diffResult.value = res;
    diffDrawerOpen.value = true;
  }

  async function openSnapshotDetail(snapshotId: string, label: string) {
    const gen = ++detailGeneration;
    const res = await vaultGetSnapshotDetail(snapshotId);
    if (gen !== detailGeneration) return;
    snapshotDetailLabel.value = label;
    snapshotDetail.value = res;
    contentDrawerOpen.value = true;
  }

  async function acceptSuggestion(gameId: string, suggestionId: string, ruleYaml = "") {
    return withBusy(gameId, async () => {
      await vaultApplyRule(gameId, ruleYaml, suggestionId);
      suggestionSheetOpen.value = false;
      if (loadedGameId.value === gameId) {
        await loadWorkbench(gameId);
      }
    });
  }

  async function saveManualRule(gameId: string, scopes: ScopeRule[]) {
    return withBusy(gameId, async () => {
      const saved = await vaultSaveManualRule(gameId, scopes);
      ruleEditorOpen.value = false;
      if (loadedGameId.value === gameId) {
        await loadWorkbench(gameId);
      }
      return saved;
    });
  }

  async function dismissSuggestion(gameId: string, suggestionId: string) {
    await vaultDismissSuggestion(suggestionId);
    if (loadedGameId.value === gameId) {
      pendingSuggestions.value = pendingSuggestions.value.filter(
        (s) => s.suggestion_id !== suggestionId,
      );
    }
  }

  async function setSteamIdOverride(gameId: string, steamId: string | null) {
    await vaultSetSteamIdOverride(gameId, steamId);
    if (loadedGameId.value === gameId) {
      await loadWorkbench(gameId);
    }
  }

  async function exportLudusavi(gameId: string) {
    return vaultExportLudusaviYaml(gameId);
  }

  async function verifyAndGc(runGc: boolean, gameId?: string) {
    return vaultVerifyAndGc(runGc, gameId);
  }

  async function reloadBranchSnapshots(gameId: string, branch: string) {
    const list = await vaultListSnapshots(gameId, branch, 100);
    if (loadedGameId.value === gameId) {
      snapshots.value = list;
    }
  }

  function mergeDeviceNames(map?: Record<string, string> | null) {
    if (!map) return;
    const entries = Object.entries(map).filter(([k, v]) => k && v);
    if (!entries.length) return;
    deviceNames.value = { ...deviceNames.value, ...Object.fromEntries(entries) };
  }

  function applySyncedRemoteTip(remoteId: string, tipSnapshotId: string) {
    if (!tipSnapshotId) return;
    let changed = false;
    const next = syncRefs.value.map((r) => {
      if (r.remoteId === remoteId && r.remoteTipId !== tipSnapshotId) {
        changed = true;
        return { ...r, remoteTipId: tipSnapshotId, inSyncWithHead: true };
      }
      return r;
    });
    if (changed) {
      syncRefs.value = next;
    }
  }

  return {
    loadedGameId,
    loadGeneration,
    loading,
    game,
    localBodyPresent,
    installedBodyMeta,
    activeRule,
    pendingSuggestions,
    branches,
    snapshots,
    workspaceDiff,
    syncRefs,
    deviceNames,
    busyGameIds,
    mergeDeviceNames,
    applySyncedRemoteTip,
    diffDrawerOpen,
    diffResult,
    diffLabel,
    contentDrawerOpen,
    snapshotDetail,
    snapshotDetailLabel,
    suggestionSheetOpen,
    ruleEditorOpen,
    loadWorkbench,
    commitManual,
    createBranch,
    switchBranch,
    restoreSnapshot,
    openSnapshotDiff,
    openSnapshotDetail,
    acceptSuggestion,
    saveManualRule,
    dismissSuggestion,
    setSteamIdOverride,
    exportLudusavi,
    verifyAndGc,
    reloadBranchSnapshots,
  };
});
