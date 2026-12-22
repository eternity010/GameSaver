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
import {
  FileDiff,
  FileText,
  FolderOpen,
  HardDrive,
  KeyRound,
  Search,
  X,
} from "lucide-vue-next";
import { computed, ref, watch } from "vue";
import type { SnapshotFileItemView } from "../../api/types";
import { useToastStore } from "../../stores/toast";
import { useVaultStore } from "../../stores/vault";
import { extractErrorMessage, formatBytes, formatUnixTime } from "../../utils/format";

const vault = useVaultStore();
const toast = useToastStore();
const filterText = ref("");

watch(
  () => [vault.contentDrawerOpen, vault.snapshotDetail?.snapshotId],
  () => {
    filterText.value = "";
  },
);

interface ScopeFileGroup {
  key: string;
  scopeRootTemplate: string;
  resolvedRoot: string | null;
  totalBytes: number;
  files: SnapshotFileItemView[];
}

const groupedFiles = computed<ScopeFileGroup[]>(() => {
  const detail = vault.snapshotDetail;
  if (!detail) return [];
  const q = filterText.value.trim().toLowerCase();
  const map = new Map<string, ScopeFileGroup>();
  for (const f of detail.files) {
    if (
      q &&
      !f.relPath.toLowerCase().includes(q) &&
      !f.scopeRootTemplate.toLowerCase().includes(q)
    ) {
      continue;
    }
    const key = `${f.scopeId}::${f.scopeRootTemplate}`;
    let group = map.get(key);
    if (!group) {
      group = {
        key,
        scopeRootTemplate: f.scopeRootTemplate,
        resolvedRoot: f.resolvedRoot,
        totalBytes: 0,
        files: [],
      };
      map.set(key, group);
    }
    group.totalBytes += f.size;
    group.files.push(f);
  }
  return Array.from(map.values());
});

async function jumpToParentDiff() {
  const d = vault.snapshotDetail;
  if (!d?.parentId) return;
  try {
    vault.contentDrawerOpen = false;
    await vault.openSnapshotDiff(
      d.parentId,
      d.snapshotId,
      `${d.parentId.slice(0, 8)} → ${d.snapshotId.slice(0, 8)}`,
    );
  } catch (err) {
    toast.push(`获取差异失败：${extractErrorMessage(err)}`, "error");
  }
}
</script>

<template>
  <DialogRoot v-model:open="vault.contentDrawerOpen">
    <DialogPortal>
      <DialogOverlay class="fixed inset-0 z-40 bg-black/60 backdrop-blur-xs" />
      <DialogContent
        data-testid="snapshot-content-drawer"
        class="fixed right-0 top-0 z-50 flex h-full w-full max-w-xl flex-col border-l border-slate-700/80 bg-surface shadow-2xl focus:outline-none"
      >
        <div class="flex items-center justify-between border-b border-slate-800 px-5 py-4">
          <div class="min-w-0">
            <DialogTitle class="text-sm font-semibold text-white">快照保存内容清单</DialogTitle>
            <DialogDescription class="mt-0.5 truncate font-mono text-xs text-slate-400">
              {{ vault.snapshotDetailLabel }}
            </DialogDescription>
          </div>
          <DialogClose
            class="rounded-md p-1 text-slate-400 hover:bg-elevated hover:text-white cursor-pointer"
            aria-label="关闭内容清单抽屉"
          >
            <X :size="17" />
          </DialogClose>
        </div>

        <div v-if="vault.snapshotDetail" class="flex-1 space-y-4 overflow-y-auto p-5 text-xs">
          <!-- 顶部摘要 -->
          <div class="flex flex-wrap items-center gap-2">
            <span class="inline-flex items-center gap-1 rounded-full bg-brand/15 px-2.5 py-1 font-medium text-blue-300">
              <FileText :size="12" />
              {{ vault.snapshotDetail.files.length }} 个文件
            </span>
            <span class="inline-flex items-center gap-1 rounded-full bg-elevated px-2.5 py-1 text-slate-300">
              <HardDrive :size="12" />
              逻辑总计 {{ formatBytes(vault.snapshotDetail.totalLogicalBytes) }}
            </span>
            <span
              v-if="vault.snapshotDetail.registries.length"
              class="inline-flex items-center gap-1 rounded-full bg-warn/15 px-2.5 py-1 text-amber-200"
            >
              <KeyRound :size="12" />
              {{ vault.snapshotDetail.registries.length }} 个注册表键
            </span>
            <span class="ml-auto font-mono text-[11px] text-slate-500">
              {{ formatUnixTime(vault.snapshotDetail.createdAt) }}
            </span>
          </div>

          <!-- 文件较多时提供即时筛选 -->
          <div v-if="vault.snapshotDetail.files.length > 5" class="relative">
            <Search :size="13" class="pointer-events-none absolute left-3 top-1/2 -translate-y-1/2 text-slate-500" />
            <input
              v-model="filterText"
              type="text"
              data-testid="snapshot-content-filter"
              placeholder="按文件名或路径筛选..."
              class="w-full rounded-lg border border-slate-700 bg-canvas py-1.5 pl-8 pr-3 text-xs text-slate-100 placeholder:text-slate-500 focus:border-brand focus:outline-none"
            />
          </div>

          <!-- 按作用域分组展示全部受保护文件 -->
          <div v-if="groupedFiles.length" class="space-y-3">
            <div
              v-for="group in groupedFiles"
              :key="group.key"
              class="overflow-hidden rounded-xl border border-slate-800 bg-canvas"
            >
              <div class="border-b border-slate-800/80 bg-elevated/40 px-3.5 py-2.5">
                <div class="flex items-center justify-between gap-2">
                  <span class="flex min-w-0 items-center gap-1.5 font-mono text-[11px] font-semibold text-emerald-300">
                    <FolderOpen :size="13" class="shrink-0 text-guard" />
                    <span class="break-all">{{ group.scopeRootTemplate }}</span>
                  </span>
                  <span class="shrink-0 font-mono text-[10px] text-slate-400">
                    {{ group.files.length }} 文件 · {{ formatBytes(group.totalBytes) }}
                  </span>
                </div>
                <div
                  v-if="group.resolvedRoot"
                  class="mt-1 break-all font-mono text-[10px] text-slate-500"
                >
                  本机路径：{{ group.resolvedRoot }}
                </div>
              </div>

              <ul class="divide-y divide-slate-800/60">
                <li
                  v-for="f in group.files"
                  :key="`${group.key}/${f.relPath}`"
                  class="flex items-center justify-between gap-3 px-3.5 py-2 hover:bg-elevated/30"
                >
                  <div class="min-w-0">
                    <div class="break-all font-mono text-[11px] text-slate-100">
                      {{ f.relPath }}
                    </div>
                    <div class="mt-0.5 flex flex-wrap items-center gap-2 font-mono text-[10px] text-slate-500">
                      <span>修改于 {{ formatUnixTime(f.mtimeUnix) }}</span>
                      <span>#{{ f.contentHash.slice(0, 8) }}</span>
                    </div>
                  </div>
                  <span class="shrink-0 font-mono text-[11px] font-medium text-slate-300">
                    {{ formatBytes(f.size) }}
                  </span>
                </li>
              </ul>
            </div>
          </div>

          <!-- 注册表项 -->
          <div v-if="vault.snapshotDetail.registries.length" class="space-y-2">
            <h4 class="flex items-center gap-1.5 font-semibold text-slate-200">
              <KeyRound :size="13" class="text-warn" />
              保存的 HKCU 注册表项（{{ vault.snapshotDetail.registries.length }}）
            </h4>
            <div
              v-for="reg in vault.snapshotDetail.registries"
              :key="`${reg.scopeId}-${reg.rootTemplate}`"
              class="rounded-lg border border-slate-800 bg-canvas px-3.5 py-2.5"
            >
              <div class="break-all font-mono text-[11px] text-amber-200">
                {{ reg.rootTemplate }}
              </div>
              <div class="mt-1 flex items-center gap-3 font-mono text-[10px] text-slate-500">
                <span>{{ reg.keyCount }} 个子键 · {{ reg.valueCount }} 个键值</span>
                <span>#{{ reg.treeHash.slice(0, 8) }}</span>
              </div>
            </div>
          </div>

          <div
            v-if="!groupedFiles.length && !vault.snapshotDetail.registries.length"
            class="rounded-lg border border-slate-800 bg-canvas py-10 text-center text-slate-500"
          >
            {{ filterText.trim() ? "没有匹配当前筛选条件的文件。" : "该快照不包含任何文件或注册表项。" }}
          </div>
        </div>

        <div
          v-if="vault.snapshotDetail?.parentId"
          class="flex items-center justify-end border-t border-slate-800 px-5 py-3"
        >
          <button
            type="button"
            data-testid="content-drawer-jump-diff"
            class="inline-flex items-center gap-1.5 rounded-lg border border-slate-700 bg-elevated px-3 py-1.5 text-xs text-slate-200 hover:bg-slate-700 cursor-pointer"
            @click="jumpToParentDiff"
          >
            <FileDiff :size="13" />
            对比与上一版本差异
          </button>
        </div>
      </DialogContent>
    </DialogPortal>
  </DialogRoot>
</template>
