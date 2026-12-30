<script setup lang="ts">
import {
  DialogClose,
  DialogContent,
  DialogDescription,
  DialogOverlay,
  DialogPortal,
  DialogRoot,
  DialogTitle,
} from "reka-ui";
import { GitBranch, GitMerge, Laptop, Monitor, X } from "lucide-vue-next";
import { computed, ref } from "vue";
import type { ConflictResolutionChoice } from "../../api/types";
import { useLibraryStore } from "../../stores/library";
import { useSettingsStore } from "../../stores/settings";
import { useSyncStore } from "../../stores/sync";
import { useToastStore } from "../../stores/toast";
import { useVaultStore } from "../../stores/vault";
import { extractErrorMessage, formatUnixTime } from "../../utils/format";
import { resolveDeviceOrigin } from "./snapshotFormat";

const library = useLibraryStore();
const settings = useSettingsStore();
const vault = useVaultStore();
const sync = useSyncStore();
const toast = useToastStore();

function formatConflictDevice(deviceId: string): string {
  return resolveDeviceOrigin(
    deviceId,
    settings.settings.deviceId,
    settings.settings.deviceName,
    vault.deviceNames,
  ).label;
}

const splitBranchName = ref("alt-run");
const resolving = ref(false);

const open = computed({
  get: () => Boolean(sync.conflictTarget && sync.conflictComparison),
  set: (v: boolean) => {
    if (!v) sync.closeConflict();
  },
});

const comp = computed(() => sync.conflictComparison);

async function resolveWith(choice: ConflictResolutionChoice) {
  if (!sync.conflictTarget) return;
  const gameId = sync.conflictTarget.gameId;
  resolving.value = true;
  try {
    await sync.resolveActiveConflict(choice);
    toast.push("云端冲突已按非破坏式 Merge 策略解决", "success");
    await Promise.all([
      vault.loadedGameId === gameId ? vault.loadWorkbench(gameId) : Promise.resolve(),
      library.loadGames(),
    ]);
  } catch (err) {
    toast.push(`冲突裁决失败：${extractErrorMessage(err)}`, "error");
  } finally {
    resolving.value = false;
  }
}
</script>

<template>
  <DialogRoot v-model:open="open">
    <DialogPortal>
      <DialogOverlay class="fixed inset-0 z-40 bg-black/70 backdrop-blur-xs" />
      <DialogContent
        v-if="comp"
        data-testid="conflict-resolve-dialog"
        class="fixed left-1/2 top-1/2 z-50 flex max-h-[86vh] w-full max-w-3xl -translate-x-1/2 -translate-y-1/2 flex-col rounded-xl border border-danger/40 bg-surface shadow-2xl focus:outline-none"
      >
        <div class="flex items-center justify-between border-b border-slate-800 px-5 py-4">
          <div>
            <DialogTitle class="text-base font-semibold text-white">
              双边云端存档冲突裁决
            </DialogTitle>
            <DialogDescription class="mt-0.5 text-xs text-slate-400">
              基于共同祖先快照的非破坏式 Merge 裁决：无论选择哪一侧，历史双亲快照均永久可回退。
            </DialogDescription>
          </div>
          <DialogClose
            class="rounded-md p-1 text-slate-400 hover:bg-elevated hover:text-white cursor-pointer"
            aria-label="关闭冲突弹窗"
          >
            <X :size="18" />
          </DialogClose>
        </div>

        <div class="grid flex-1 grid-cols-1 gap-4 overflow-y-auto p-5 md:grid-cols-2">
          <!-- 左侧：本机分支 -->
          <div class="space-y-3 rounded-xl border border-slate-700 bg-canvas p-4 text-xs">
            <div class="flex items-center justify-between">
              <span class="flex items-center gap-1.5 font-semibold text-white">
                <Monitor :size="14" class="text-brand" />
                本机分支 ({{ comp.local_branch }})
              </span>
              <span class="font-mono text-[11px] text-slate-500">
                {{ comp.local_tip_id.slice(0, 12) }}
              </span>
            </div>
            <div class="text-[11px] text-slate-400">
              设备：{{ formatConflictDevice(comp.local_device_id) }} · {{ formatUnixTime(comp.local_updated_at) }}
            </div>
            <div class="rounded-lg border border-slate-800 bg-surface p-3 text-[11px]">
              <div class="text-guard">
                + 新增 {{ comp.local_diff_from_base.added_files.length }} 个文件
              </div>
              <div class="text-live">
                ~ 修改 {{ comp.local_diff_from_base.modified_files.length }} 个文件
              </div>
              <div class="text-danger">
                - 删除 {{ comp.local_diff_from_base.removed_files.length }} 个文件
              </div>
              <ul class="mt-2 space-y-0.5 font-mono text-[10px] text-slate-400">
                <li
                  v-for="f in [
                    ...comp.local_diff_from_base.added_files,
                    ...comp.local_diff_from_base.modified_files,
                  ].slice(0, 6)"
                  :key="f"
                  class="truncate"
                >
                  {{ f }}
                </li>
              </ul>
            </div>
          </div>

          <!-- 右侧：云端冲突分支 -->
          <div class="space-y-3 rounded-xl border border-warn/40 bg-canvas p-4 text-xs">
            <div class="flex items-center justify-between">
              <span class="flex items-center gap-1.5 font-semibold text-amber-200">
                <Laptop :size="14" class="text-warn" />
                远端分叉 ({{ comp.conflict_branch }})
              </span>
              <span class="font-mono text-[11px] text-slate-500">
                {{ comp.remote_tip_id.slice(0, 12) }}
              </span>
            </div>
            <div class="text-[11px] text-slate-400">
              设备：{{ formatConflictDevice(comp.remote_device_id) }} · {{ formatUnixTime(comp.remote_updated_at) }}
            </div>
            <div class="rounded-lg border border-slate-800 bg-surface p-3 text-[11px]">
              <div class="text-guard">
                + 新增 {{ comp.remote_diff_from_base.added_files.length }} 个文件
              </div>
              <div class="text-live">
                ~ 修改 {{ comp.remote_diff_from_base.modified_files.length }} 个文件
              </div>
              <div class="text-danger">
                - 删除 {{ comp.remote_diff_from_base.removed_files.length }} 个文件
              </div>
              <ul class="mt-2 space-y-0.5 font-mono text-[10px] text-slate-400">
                <li
                  v-for="f in [
                    ...comp.remote_diff_from_base.added_files,
                    ...comp.remote_diff_from_base.modified_files,
                  ].slice(0, 6)"
                  :key="f"
                  class="truncate"
                >
                  {{ f }}
                </li>
              </ul>
            </div>
          </div>
        </div>

        <div class="space-y-3 border-t border-slate-800 px-5 py-4">
          <div class="flex flex-wrap items-center gap-2">
            <button
              type="button"
              :disabled="resolving"
              data-testid="resolve-keep-local-btn"
              class="flex items-center gap-1.5 rounded-lg bg-brand px-3.5 py-2 text-xs font-semibold text-white hover:bg-blue-500 disabled:opacity-50 cursor-pointer"
              @click="resolveWith('KeepLocalAndSupersede')"
            >
              <GitMerge :size="14" />
              以本机进度为准（保留双亲历史）
            </button>
            <button
              type="button"
              :disabled="resolving"
              data-testid="resolve-adopt-remote-btn"
              class="flex items-center gap-1.5 rounded-lg bg-warn px-3.5 py-2 text-xs font-semibold text-slate-950 hover:bg-amber-400 disabled:opacity-50 cursor-pointer"
              @click="resolveWith('AdoptRemoteAndSupersede')"
            >
              <GitMerge :size="14" />
              采纳云端进度并覆盖本机
            </button>
          </div>

          <div class="flex flex-wrap items-center gap-2 border-t border-slate-800/80 pt-3">
            <input
              v-model="splitBranchName"
              type="text"
              placeholder="独立分支名，如 handheld-run"
              class="w-56 rounded-lg border border-slate-700 bg-canvas px-3 py-1.5 text-xs text-slate-100 focus:border-brand focus:outline-none"
            />
            <button
              type="button"
              :disabled="resolving || !splitBranchName.trim()"
              data-testid="resolve-split-branch-btn"
              class="flex items-center gap-1.5 rounded-lg border border-slate-600 bg-elevated px-3 py-1.5 text-xs font-medium text-slate-200 hover:bg-slate-700 disabled:opacity-50 cursor-pointer"
              @click="
                resolveWith({
                  SplitIntoIndependentBranch: { new_branch_name: splitBranchName.trim() },
                })
              "
            >
              <GitBranch :size="13" />
              保留双方：将远端转为独立周目分支
            </button>
          </div>
        </div>
      </DialogContent>
    </DialogPortal>
  </DialogRoot>
</template>
