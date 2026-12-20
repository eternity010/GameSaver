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
import { FileMinus2, FilePenLine, FilePlus2, KeyRound, X } from "lucide-vue-next";
import { useVaultStore } from "../../stores/vault";

const vault = useVaultStore();
</script>

<template>
  <DialogRoot v-model:open="vault.diffDrawerOpen">
    <DialogPortal>
      <DialogOverlay class="fixed inset-0 z-40 bg-black/60 backdrop-blur-xs" />
      <DialogContent
        data-testid="snapshot-diff-drawer"
        class="fixed right-0 top-0 z-50 flex h-full w-full max-w-lg flex-col border-l border-slate-700/80 bg-surface shadow-2xl focus:outline-none"
      >
        <div class="flex items-center justify-between border-b border-slate-800 px-5 py-4">
          <div class="min-w-0">
            <DialogTitle class="text-sm font-semibold text-white">快照差异对比</DialogTitle>
            <DialogDescription class="mt-0.5 truncate font-mono text-xs text-slate-400">
              {{ vault.diffLabel }}
            </DialogDescription>
          </div>
          <DialogClose
            class="rounded-md p-1 text-slate-400 hover:bg-elevated hover:text-white cursor-pointer"
            aria-label="关闭差异抽屉"
          >
            <X :size="17" />
          </DialogClose>
        </div>

        <div v-if="vault.diffResult" class="flex-1 space-y-5 overflow-y-auto p-5 text-xs">
          <section v-if="vault.diffResult.added_files.length">
            <h4 class="mb-2 flex items-center gap-1.5 font-semibold text-guard">
              <FilePlus2 :size="14" />
              新增文件 ({{ vault.diffResult.added_files.length }})
            </h4>
            <ul class="space-y-1 rounded-lg border border-slate-800 bg-canvas p-3 font-mono text-[11px] text-emerald-300">
              <li v-for="f in vault.diffResult.added_files" :key="f" class="break-all">+ {{ f }}</li>
            </ul>
          </section>

          <section v-if="vault.diffResult.modified_files.length">
            <h4 class="mb-2 flex items-center gap-1.5 font-semibold text-live">
              <FilePenLine :size="14" />
              修改文件 ({{ vault.diffResult.modified_files.length }})
            </h4>
            <ul class="space-y-1 rounded-lg border border-slate-800 bg-canvas p-3 font-mono text-[11px] text-sky-300">
              <li v-for="f in vault.diffResult.modified_files" :key="f" class="break-all">~ {{ f }}</li>
            </ul>
          </section>

          <section v-if="vault.diffResult.removed_files.length">
            <h4 class="mb-2 flex items-center gap-1.5 font-semibold text-danger">
              <FileMinus2 :size="14" />
              删除文件 ({{ vault.diffResult.removed_files.length }})
            </h4>
            <ul class="space-y-1 rounded-lg border border-slate-800 bg-canvas p-3 font-mono text-[11px] text-rose-300">
              <li v-for="f in vault.diffResult.removed_files" :key="f" class="break-all">- {{ f }}</li>
            </ul>
          </section>

          <section v-if="vault.diffResult.changed_registries.length">
            <h4 class="mb-2 flex items-center gap-1.5 font-semibold text-warn">
              <KeyRound :size="14" />
              注册表变更 ({{ vault.diffResult.changed_registries.length }})
            </h4>
            <ul class="space-y-1 rounded-lg border border-slate-800 bg-canvas p-3 font-mono text-[11px] text-amber-200">
              <li v-for="r in vault.diffResult.changed_registries" :key="r" class="break-all">
                * {{ r }}
              </li>
            </ul>
          </section>

          <div
            v-if="
              !vault.diffResult.added_files.length &&
              !vault.diffResult.modified_files.length &&
              !vault.diffResult.removed_files.length &&
              !vault.diffResult.changed_registries.length
            "
            class="rounded-lg border border-slate-800 bg-canvas py-10 text-center text-slate-500"
          >
            两个快照内容完全一致，无文件或注册表差异。
          </div>
        </div>
      </DialogContent>
    </DialogPortal>
  </DialogRoot>
</template>
