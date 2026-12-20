<script setup lang="ts">
import type { UnlistenFn } from "@tauri-apps/api/event";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { FileDown } from "lucide-vue-next";
import { onMounted, onUnmounted, ref } from "vue";
import { useLibraryStore } from "../../stores/library";

const library = useLibraryStore();
const draggingOver = ref(false);
let unlisten: UnlistenFn | null = null;

onMounted(async () => {
  try {
    unlisten = await getCurrentWebview().onDragDropEvent((event) => {
      const payload = event.payload;
      if (payload.type === "enter" || payload.type === "over") {
        draggingOver.value = true;
      } else if (payload.type === "drop") {
        draggingOver.value = false;
        if (payload.paths?.length) {
          library.openDialogWithDroppedPaths(payload.paths);
        }
      } else {
        draggingOver.value = false;
      }
    });
  } catch {
    // 非 Tauri 宿主环境（如 Vitest / 浏览器预览）下安全跳过原生 WebView 拖放绑定
  }
});

onUnmounted(() => {
  unlisten?.();
  unlisten = null;
});
</script>

<template>
  <Teleport to="body">
    <div
      v-if="draggingOver"
      data-testid="global-drop-overlay"
      class="pointer-events-none fixed inset-0 z-[100] flex items-center justify-center bg-canvas/80 p-8 backdrop-blur-xs"
    >
      <div
        class="flex max-w-lg flex-col items-center gap-3 rounded-2xl border-2 border-dashed border-brand bg-surface/95 px-10 py-10 text-center shadow-2xl"
      >
        <div class="flex h-14 w-14 items-center justify-center rounded-full bg-brand/20 text-brand">
          <FileDown :size="28" />
        </div>
        <div class="text-base font-semibold text-white">松手即可零拷贝识别并添加游戏</div>
        <p class="text-xs leading-relaxed text-slate-400">
          支持直接拖入单个或多个 <code class="text-slate-200">.exe</code> 启动文件、游戏根目录或
          <code class="text-slate-200">SteamLibrary</code> 文件夹
        </p>
      </div>
    </div>
  </Teleport>
</template>
