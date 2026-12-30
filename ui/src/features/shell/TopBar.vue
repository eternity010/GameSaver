<script setup lang="ts">
import { Cloud, Gamepad2, Plus, Settings } from "lucide-vue-next";
import { useLibraryStore, type MainNavView } from "../../stores/library";
import NotificationCenter from "./NotificationCenter.vue";

const library = useLibraryStore();

function navClass(view: MainNavView) {
  return [
    "flex items-center gap-1.5 rounded-md px-3 py-1.5 text-sm font-medium transition-colors cursor-pointer",
    library.activeView === view
      ? "bg-elevated text-white shadow-sm ring-1 ring-slate-700/80"
      : "text-slate-400 hover:bg-surface hover:text-slate-200",
  ];
}
</script>

<template>
  <header
    class="flex h-12 shrink-0 items-center justify-between border-b border-slate-800/80 bg-rail px-4"
  >
    <div class="flex items-center gap-6">
      <button
        type="button"
        class="flex items-center gap-2 text-base font-semibold tracking-tight text-white cursor-pointer"
        @click="library.selectGame(null)"
      >
        <Gamepad2 :size="20" class="text-brand" />
        <span>GameSaver</span>
        <span class="rounded bg-brand/15 px-1.5 py-0.5 text-[10px] font-semibold text-blue-300">
          v2.3.1
        </span>
      </button>

      <nav class="flex items-center gap-1" aria-label="主导航">
        <button
          type="button"
          data-testid="nav-library"
          :class="navClass('library')"
          @click="library.setView('library')"
        >
          <Gamepad2 :size="15" />
          <span>游戏库</span>
        </button>
        <button
          type="button"
          data-testid="nav-sync"
          :class="navClass('sync')"
          @click="library.setView('sync')"
        >
          <Cloud :size="15" />
          <span>云同步</span>
        </button>
        <button
          type="button"
          data-testid="nav-settings"
          :class="navClass('settings')"
          @click="library.setView('settings')"
        >
          <Settings :size="15" />
          <span>设置</span>
        </button>
      </nav>
    </div>

    <div class="flex items-center gap-2">
      <NotificationCenter />
      <button
        type="button"
        class="flex items-center gap-1.5 rounded-md bg-brand px-3 py-1.5 text-xs font-semibold text-white transition hover:bg-blue-500 cursor-pointer"
        @click="library.scanDialogOpen = true"
      >
        <Plus :size="15" />
        <span>添加 / 扫描游戏</span>
      </button>
    </div>
  </header>
</template>
