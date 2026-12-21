<script setup lang="ts">
import {
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogOverlay,
  AlertDialogPortal,
  AlertDialogRoot,
  AlertDialogTitle,
} from "reka-ui";
import { CheckCircle2, ChevronDown, ChevronRight, FileDiff, GitBranch, History, Pin, Plus, RotateCcw } from "lucide-vue-next";
import { computed, ref } from "vue";
import type { SnapshotSummary } from "../../api/types";
import { useLibraryStore } from "../../stores/library";
import { useSyncStore } from "../../stores/sync";
import { useToastStore } from "../../stores/toast";
import { useVaultStore } from "../../stores/vault";
import { extractErrorMessage, formatBytes, formatUnixTime } from "../../utils/format";
import BranchSyncBar from "./BranchSyncBar.vue";

const library = useLibraryStore();
const sync = useSyncStore();
const vault = useVaultStore();
const toast = useToastStore();

const creatingBranch = ref(false);
const newBranchName = ref("");
const expandedAutosaveGroups = ref<Set<string>>(new Set());
const confirmOpen = ref(false);
const confirmAction = ref<
  | { kind: "restore"; snapshot: SnapshotSummary }
  | { kind: "switch_branch"; branchName: string }
  | null
>(null);

function requestConfirm(
  action: { kind: "restore"; snapshot: SnapshotSummary } | { kind: "switch_branch"; branchName: string },
) {
  confirmAction.value = action;
  confirmOpen.value = true;
}

interface TimelineRow {
  kind: "single" | "autosave_group";
  key: string;
  snapshot?: SnapshotSummary;
  autosaves?: SnapshotSummary[];
}

const timelineRows = computed<TimelineRow[]>(() => {
  const rows: TimelineRow[] = [];
  let pendingAutosaves: SnapshotSummary[] = [];

  const flushAutosaves = () => {
    if (!pendingAutosaves.length) return;
    rows.push({
      kind: "autosave_group",
      key: `auto-${pendingAutosaves[0].snapshot_id}`,
      autosaves: pendingAutosaves,
    });
    pendingAutosaves = [];
  };

  for (const snap of vault.snapshots) {
    if (snap.kind === "autosave") {
      pendingAutosaves.push(snap);
    } else {
      flushAutosaves();
      rows.push({ kind: "single", key: snap.snapshot_id, snapshot: snap });
    }
  }
  flushAutosaves();
  return rows;
});

function toggleAutosaveGroup(key: string) {
  const next = new Set(expandedAutosaveGroups.value);
  if (next.has(key)) next.delete(key);
  else next.add(key);
  expandedAutosaveGroups.value = next;
}

function kindLabel(kind: SnapshotSummary["kind"]): string {
  return {
    exit: "退出快照",
    autosave: "局内热备",
    manual: "手动快照",
    pre_launch: "启动前保护",
    pre_restore: "恢复前保护",
    cloud_import: "云端导入",
    conflict_merge: "冲突合并",
  }[kind] ?? kind;
}

async function handleCreateBranch() {
  if (!vault.game || !newBranchName.value.trim()) return;
  try {
    await vault.createBranch(vault.game.game_id, newBranchName.value.trim());
    toast.push(`已创建新存档分支 ${newBranchName.value.trim()}`, "success");
    newBranchName.value = "";
    creatingBranch.value = false;
  } catch (err) {
    toast.push(`创建分支失败：${extractErrorMessage(err)}`, "error");
  }
}

async function executeConfirmedAction() {
  if (!vault.game || !confirmAction.value) return;
  const act = confirmAction.value;
  confirmOpen.value = false;
  confirmAction.value = null;
  try {
    if (act.kind === "restore") {
      const rep = await vault.restoreSnapshot(vault.game.game_id, act.snapshot.snapshot_id);
      toast.push(
        `已恢复到指定版本（自动生成保护点 ${rep.pre_restore_snapshot_id.slice(0, 8)}）`,
        "success",
      );
    } else {
      await vault.switchBranch(vault.game.game_id, act.branchName);
      toast.push(`已安全切换至分支 ${act.branchName}`, "success");
    }
    await library.loadGames();
  } catch (err) {
    toast.push(`操作失败：${extractErrorMessage(err)}`, "error");
  }
}

const syncedRemoteTips = computed(() => {
  const map = new Map<string, string>();
  for (const r of vault.syncRefs) {
    if (r.remoteTipId) {
      map.set(r.remoteTipId, r.remoteName);
    }
  }
  return map;
});

async function openConflictBranch(branchName: string) {
  if (!vault.game) return;
  const localBranch = vault.game.active_branch.startsWith("conflict/")
    ? (vault.branches.find((b) => !b.is_conflict)?.branch_name ?? "main")
    : vault.game.active_branch;
  try {
    await sync.openConflict({
      remoteId: sync.primaryRemote?.remoteId ?? "default",
      gameId: vault.game.game_id,
      localBranch,
      conflictBranch: branchName,
    });
  } catch (err) {
    toast.push(`加载冲突对比失败：${extractErrorMessage(err)}`, "error");
  }
}

async function handleDiff(snap: SnapshotSummary) {
  if (!snap.parent_id) {
    toast.push("该快照为首个基线版本，无父节点可对比", "info");
    return;
  }
  try {
    await vault.openSnapshotDiff(
      snap.parent_id,
      snap.snapshot_id,
      `${snap.parent_id.slice(0, 8)} → ${snap.snapshot_id.slice(0, 8)}`,
    );
  } catch (err) {
    toast.push(`获取差异失败：${extractErrorMessage(err)}`, "error");
  }
}
</script>

<template>
  <div v-if="vault.game" class="space-y-4">
    <!-- 持久化云端同步状态与操作条 -->
    <BranchSyncBar />

    <!-- 分支管理条 -->
    <div
      class="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-slate-800 bg-surface p-4"
    >
      <div class="flex flex-wrap items-center gap-2">
        <span class="flex items-center gap-1.5 text-xs font-semibold text-slate-300">
          <GitBranch :size="14" class="text-brand" />
          存档周目分支
        </span>
        <button
          v-for="b in vault.branches"
          :key="b.branch_name"
          type="button"
          :data-testid="`branch-pill-${b.branch_name}`"
          :class="[
            'rounded-full px-3 py-1 text-xs font-medium transition cursor-pointer',
            b.is_active
              ? 'bg-brand text-white'
              : b.is_conflict
                ? 'border border-danger/50 bg-danger/15 text-rose-200 hover:bg-danger/25'
                : 'border border-slate-700 bg-canvas text-slate-300 hover:bg-elevated',
          ]"
          @click="b.is_conflict ? openConflictBranch(b.branch_name) : !b.is_active && requestConfirm({ kind: 'switch_branch', branchName: b.branch_name })"
        >
          {{ b.branch_name }}<span v-if="b.is_conflict" class="ml-1 text-[10px] text-rose-300">(冲突)</span>
        </button>

        <button
          v-if="!creatingBranch"
          type="button"
          data-testid="new-branch-toggle-btn"
          class="inline-flex items-center gap-1 rounded-full border border-dashed border-slate-700 px-2.5 py-1 text-xs text-slate-400 hover:border-slate-500 hover:text-white cursor-pointer"
          @click="creatingBranch = true"
        >
          <Plus :size="12" />
          新建分支
        </button>

        <div v-else class="flex items-center gap-1.5">
          <input
            v-model="newBranchName"
            type="text"
            placeholder="例如：邪道周目"
            class="w-36 rounded-md border border-slate-700 bg-canvas px-2.5 py-1 text-xs text-white focus:border-brand focus:outline-none"
            @keyup.enter="handleCreateBranch"
          />
          <button
            type="button"
            class="rounded-md bg-brand px-2.5 py-1 text-xs font-medium text-white hover:bg-blue-500 cursor-pointer"
            @click="handleCreateBranch"
          >
            创建
          </button>
          <button
            type="button"
            class="rounded-md px-2 py-1 text-xs text-slate-400 hover:text-white cursor-pointer"
            @click="creatingBranch = false"
          >
            取消
          </button>
        </div>
      </div>
    </div>

    <!-- 时间线列表 -->
    <div class="rounded-xl border border-slate-800 bg-surface p-4">
      <div class="mb-3 flex items-center justify-between">
        <h3 class="flex items-center gap-1.5 text-xs font-semibold text-slate-200">
          <History :size="14" class="text-slate-400" />
          分支「{{ vault.game.active_branch }}」快照时间线 ({{ vault.snapshots.length }})
        </h3>
        <span class="text-[11px] text-slate-500">
          任何恢复与切分支均自动先创建 pre_restore 安全快照
        </span>
      </div>

      <div v-if="!timelineRows.length" class="py-10 text-center text-xs text-slate-500">
        当前分支尚未生成快照；点击右上角「立即手动快照」或启动游戏后自动记录。
      </div>

      <div v-else class="space-y-2">
        <template v-for="row in timelineRows" :key="row.key">
          <!-- 单条正式快照 -->
          <div
            v-if="row.kind === 'single' && row.snapshot"
            class="flex flex-wrap items-center justify-between gap-3 rounded-lg border border-slate-800 bg-canvas px-4 py-3 text-xs"
          >
            <div class="min-w-0 space-y-1">
              <div class="flex flex-wrap items-center gap-2">
                <span class="rounded bg-elevated px-2 py-0.5 text-[11px] font-medium text-blue-300">
                  {{ kindLabel(row.snapshot.kind) }}
                </span>
                <span v-if="row.snapshot.pinned" class="inline-flex items-center gap-0.5 text-warn">
                  <Pin :size="11" />
                  已固定
                </span>
                <span
                  v-if="syncedRemoteTips.has(row.snapshot.snapshot_id)"
                  :data-testid="`cloud-synced-pill-${row.snapshot.snapshot_id}`"
                  class="inline-flex items-center gap-1 rounded-full bg-guard/15 px-2 py-0.5 text-[10px] font-medium text-guard"
                >
                  <CheckCircle2 :size="11" />
                  云端最新 ({{ syncedRemoteTips.get(row.snapshot.snapshot_id) }})
                </span>
                <span class="font-medium text-white">
                  {{ row.snapshot.note || formatUnixTime(row.snapshot.created_at) }}
                </span>
                <span class="font-mono text-[11px] text-slate-500">
                  #{{ row.snapshot.snapshot_id.slice(0, 8) }}
                </span>
              </div>
              <div class="flex flex-wrap items-center gap-3 text-[11px] text-slate-500">
                <span>{{ formatUnixTime(row.snapshot.created_at) }}</span>
                <span>{{ row.snapshot.file_count }} 文件 · {{ row.snapshot.registry_count }} 注册表项</span>
                <span>
                  逻辑 {{ formatBytes(row.snapshot.logical_bytes) }} → CAS 实占
                  <strong class="text-slate-300">{{ formatBytes(row.snapshot.stored_bytes) }}</strong>
                </span>
              </div>
            </div>

            <div class="flex shrink-0 items-center gap-1.5">
              <button
                type="button"
                :data-testid="`diff-snap-${row.snapshot.snapshot_id}`"
                class="flex items-center gap-1 rounded-md border border-slate-700 bg-elevated px-2.5 py-1.5 text-[11px] text-slate-200 hover:bg-slate-700 cursor-pointer"
                @click="handleDiff(row.snapshot)"
              >
                <FileDiff :size="12" />
                差异
              </button>
              <button
                type="button"
                :data-testid="`restore-snap-${row.snapshot.snapshot_id}`"
                class="flex items-center gap-1 rounded-md border border-slate-700 bg-elevated px-2.5 py-1.5 text-[11px] text-slate-200 hover:border-brand hover:text-white cursor-pointer"
                @click="requestConfirm({ kind: 'restore', snapshot: row.snapshot })"
              >
                <RotateCcw :size="12" />
                恢复
              </button>
            </div>
          </div>

          <!-- 可折叠局内热备 autosave 组 -->
          <div
            v-else-if="row.kind === 'autosave_group' && row.autosaves"
            class="rounded-lg border border-slate-800/80 bg-canvas/70"
          >
            <button
              type="button"
              :data-testid="`autosave-group-${row.key}`"
              class="flex w-full items-center justify-between px-4 py-2.5 text-left text-xs text-slate-300 hover:bg-elevated/40 cursor-pointer"
              @click="toggleAutosaveGroup(row.key)"
            >
              <span class="flex items-center gap-2">
                <ChevronDown v-if="expandedAutosaveGroups.has(row.key)" :size="14" />
                <ChevronRight v-else :size="14" />
                <span class="rounded bg-live/15 px-2 py-0.5 text-[10px] font-medium text-live">
                  局内热备组
                </span>
                <span>共 {{ row.autosaves.length }} 次无锁增量自动备份</span>
              </span>
              <span class="text-[11px] text-slate-500">
                最新 {{ formatUnixTime(row.autosaves[0].created_at) }}
              </span>
            </button>

            <div
              v-if="expandedAutosaveGroups.has(row.key)"
              class="space-y-1.5 border-t border-slate-800/80 px-4 py-2.5"
            >
              <div
                v-for="autoSnap in row.autosaves"
                :key="autoSnap.snapshot_id"
                class="flex items-center justify-between rounded-md bg-surface px-3 py-2 text-[11px]"
              >
              <div class="flex items-center gap-3 text-slate-300">
                  <span class="font-mono text-slate-500">#{{ autoSnap.snapshot_id.slice(0, 8) }}</span>
                  <span>{{ formatUnixTime(autoSnap.created_at) }}</span>
                  <span class="text-slate-500">增量实占 {{ formatBytes(autoSnap.stored_bytes) }}</span>
                </div>
                <div class="flex items-center gap-1.5">
                  <button type="button" class="rounded border border-slate-700 px-2 py-1 text-slate-300 hover:bg-elevated cursor-pointer" @click="handleDiff(autoSnap)">差异</button>
                  <button type="button" class="rounded border border-slate-700 px-2 py-1 text-slate-300 hover:border-brand cursor-pointer" @click="requestConfirm({ kind: 'restore', snapshot: autoSnap })">恢复</button>
                </div>
              </div>
            </div>
          </div>
        </template>
      </div>
    </div>

    <!-- Reka UI AlertDialog 安全确认对话框 -->
    <AlertDialogRoot v-model:open="confirmOpen">
      <AlertDialogPortal>
        <AlertDialogOverlay class="fixed inset-0 z-40 bg-black/70 backdrop-blur-xs" />
        <AlertDialogContent
          data-testid="vault-confirm-dialog"
          class="fixed left-1/2 top-1/2 z-50 w-full max-w-md -translate-x-1/2 -translate-y-1/2 rounded-xl border border-slate-700 bg-surface p-5 shadow-2xl focus:outline-none"
        >
          <AlertDialogTitle class="text-sm font-semibold text-white">
            {{ confirmAction?.kind === "switch_branch" ? `确认切换到分支「${confirmAction.branchName}」？` : "确认恢复到选定历史快照？" }}
          </AlertDialogTitle>
          <AlertDialogDescription class="mt-2 text-xs leading-relaxed text-slate-400">
            系统会先自动为当前工作区保存一份 <code class="text-slate-200">pre_restore</code> 保护快照，校验后原子替换；遇文件锁定将自动回滚。
          </AlertDialogDescription>
          <div class="mt-5 flex justify-end gap-2">
            <AlertDialogCancel class="rounded-lg border border-slate-700 px-3.5 py-1.5 text-xs text-slate-300 hover:bg-elevated cursor-pointer">取消</AlertDialogCancel>
            <AlertDialogAction data-testid="vault-confirm-proceed-btn" class="rounded-lg bg-brand px-4 py-1.5 text-xs font-semibold text-white hover:bg-blue-500 cursor-pointer" @click="executeConfirmedAction">确认执行</AlertDialogAction>
          </div>
        </AlertDialogContent>
      </AlertDialogPortal>
    </AlertDialogRoot>
  </div>
</template>
