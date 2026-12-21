<script setup lang="ts">
import { open } from "@tauri-apps/plugin-dialog";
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
  Camera,
  ClipboardPaste,
  Globe,
  ImagePlus,
  Keyboard,
  Link2,
  Loader2,
  RotateCcw,
  Sparkles,
  X,
} from "lucide-vue-next";
import { computed, onUnmounted, ref, watch } from "vue";
import GameCoverThumb from "../../components/GameCoverThumb.vue";
import { useLibraryStore } from "../../stores/library";
import { useToastStore } from "../../stores/toast";
import { extractErrorMessage } from "../../utils/format";
import CoverCropModal from "./CoverCropModal.vue";

const library = useLibraryStore();
const toast = useToastStore();

const imageUrl = ref("");
const busy = ref(false);
const capturing = ref(false);

const targetGame = computed(() =>
  library.coverPickerGameId
    ? library.games.find((g) => g.gameId === library.coverPickerGameId) ?? null
    : null,
);
const isOpen = computed(() => Boolean(library.coverPickerGameId && targetGame.value));

const currentCover = computed(() =>
  targetGame.value ? library.coversByGameId[targetGame.value.gameId] ?? null : null,
);

const isArmedForThisGame = computed(
  () =>
    Boolean(targetGame.value) &&
    library.armedCapture?.gameId === targetGame.value?.gameId,
);

const sourceLabel = computed(() => {
  const src = currentCover.value?.source;
  if (src === "custom") return "自定义封面（支持随跨机目录同步）";
  if (src === "steam_cache") return "已自动读取本机 Steam 官图缓存";
  if (src === "game_dir") return "已自动识别游戏目录自带封面/标题图";
  return "默认渐变占位封面";
});

function handleDialogOpenChange(v: boolean) {
  if (!v && !library.pendingCapturedCover) {
    if (library.armedCapture) void library.discardCoverCapture();
    library.closeCoverPicker();
  }
}

function onWindowPaste(ev: ClipboardEvent) {
  if (!isOpen.value || !targetGame.value || busy.value || library.pendingCapturedCover) return;
  const active = document.activeElement;
  const isTypingUrl =
    active instanceof HTMLInputElement || active instanceof HTMLTextAreaElement;
  const items = Array.from(ev.clipboardData?.items ?? []);
  const hasImageItem = items.some((it) => it.type.startsWith("image/"));
  if (isTypingUrl && !hasImageItem) return;
  ev.preventDefault();
  void handlePasteClipboard();
}

watch(
  () => library.coverPickerGameId,
  (gid) => {
    imageUrl.value = "";
    if (gid) {
      void library.loadCover(gid);
      window.addEventListener("paste", onWindowPaste);
    } else {
      window.removeEventListener("paste", onWindowPaste);
      if (library.armedCapture && !library.pendingCapturedCover) {
        void library.discardCoverCapture();
      }
    }
  },
  { immediate: true },
);

onUnmounted(() => {
  window.removeEventListener("paste", onWindowPaste);
  if (library.armedCapture && !library.pendingCapturedCover) {
    void library.discardCoverCapture();
  }
});

async function runBusy(action: () => Promise<void>, errPrefix: string, errLevel: "error" | "warn" = "error") {
  busy.value = true;
  try {
    await action();
  } catch (err) {
    toast.push(`${errPrefix}：${extractErrorMessage(err)}`, errLevel, 5000);
  } finally {
    busy.value = false;
  }
}

async function handleArmHotkeyCapture() {
  if (!targetGame.value) return;
  const gameId = targetGame.value.gameId;
  await runBusy(async () => {
    const view = await library.armCoverCapture(gameId);
    toast.push(`已就绪：切到游戏或目标窗口后按 ${view.shortcut} 即可自动截屏裁剪`, "info", 6000);
  }, "启动快捷键截屏失败");
}

async function handleCancelArmedCapture() {
  await library.discardCoverCapture();
  toast.push("已取消快捷键截屏等待", "info");
}

async function captureAndOpenCropper(gameId: string, errPrefix: string) {
  capturing.value = true;
  try {
    await runBusy(async () => {
      const frame = await library.captureScreenFrame(240);
      library.openCropperWithFrame(gameId, frame);
    }, errPrefix);
  } finally {
    capturing.value = false;
  }
}

async function handleCaptureScreenNow() {
  if (!targetGame.value) return;
  await captureAndOpenCropper(targetGame.value.gameId, "截取当前屏幕失败");
}

async function handleConfirmCrop(dataUrl: string) {
  const pending = library.pendingCapturedCover;
  if (!pending) return;
  await runBusy(async () => {
    await library.setCoverDataUrl(pending.gameId, dataUrl);
    library.clearPendingCapturedCover();
    toast.push("已裁剪并保存游戏封面（支持随云目录同步）", "success");
  }, "保存裁剪封面失败");
}

async function handleRecaptureFromCropper() {
  const pending = library.pendingCapturedCover;
  if (!pending) return;
  library.clearPendingCapturedCover();
  await captureAndOpenCropper(pending.gameId, "重新截屏失败");
}

async function handlePasteClipboard() {
  if (!targetGame.value) return;
  const gameId = targetGame.value.gameId;
  await runBusy(async () => {
    await library.setCoverClipboard(gameId);
    toast.push("已从剪贴板应用游戏封面", "success");
  }, "剪贴板读取失败", "warn");
}

async function handlePickLocalFile() {
  if (!targetGame.value) return;
  const game = targetGame.value;
  await runBusy(async () => {
    const picked = await open({
      directory: false,
      multiple: false,
      title: `为「${game.displayName}」选择封面图片`,
      filters: [{ name: "图片文件", extensions: ["png", "jpg", "jpeg", "webp", "gif"] }],
    });
    if (typeof picked !== "string" || !picked) return;
    await library.setCoverFile(game.gameId, picked);
    toast.push("游戏封面已更新并持久化保存", "success");
  }, "设置封面失败");
}

async function handleFetchUrl(customUrl?: string) {
  if (!targetGame.value) return;
  const target = (customUrl ?? imageUrl.value).trim();
  if (!target) {
    toast.push("请先输入图片链接", "warn");
    return;
  }
  const gameId = targetGame.value.gameId;
  await runBusy(async () => {
    await library.setCoverUrl(gameId, target);
    imageUrl.value = "";
    toast.push("已下载并保存游戏封面", "success");
  }, "拉取网络封面失败");
}

async function handleFetchSteamOfficial() {
  if (!targetGame.value?.platformAppId) return;
  await handleFetchUrl(
    `https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/${targetGame.value.platformAppId}/header.jpg`,
  );
}

async function handleClearCustom() {
  if (!targetGame.value) return;
  const gameId = targetGame.value.gameId;
  await runBusy(async () => {
    await library.clearCover(gameId);
    toast.push("已清除自定义封面，恢复自动识别", "info");
  }, "恢复封面失败");
}
</script>

<template>
  <DialogRoot :open="isOpen && !library.pendingCapturedCover" @update:open="handleDialogOpenChange">
    <DialogPortal>
      <DialogOverlay class="fixed inset-0 z-40 bg-black/70 backdrop-blur-xs" />
      <DialogContent
        v-if="targetGame"
        data-testid="cover-picker-dialog"
        class="fixed left-1/2 top-1/2 z-50 w-full max-w-lg -translate-x-1/2 -translate-y-1/2 rounded-xl border border-slate-700 bg-surface shadow-2xl focus:outline-none"
      >
        <div class="flex items-center justify-between border-b border-slate-800 px-5 py-4">
          <div>
            <DialogTitle class="text-base font-semibold text-white">
              设置游戏封面 · {{ targetGame.displayName }}
            </DialogTitle>
            <DialogDescription class="mt-0.5 text-xs text-slate-400">
              游玩任意在库游戏时直接按 <code class="text-blue-300">Ctrl + Alt + S</code> 即可截取游戏窗口并弹出 16:9 裁剪。
            </DialogDescription>
          </div>
          <DialogClose
            class="rounded-md p-1 text-slate-400 hover:bg-elevated hover:text-white cursor-pointer"
            aria-label="关闭"
          >
            <X :size="18" />
          </DialogClose>
        </div>

        <div class="space-y-4 p-5 text-xs">
          <!-- 当前封面实时预览 -->
          <div class="overflow-hidden rounded-xl border border-slate-800 bg-canvas">
            <div class="aspect-[460/215] w-full">
              <GameCoverThumb
                :game-id="targetGame.gameId"
                :display-name="targetGame.displayName"
                size="card"
              />
            </div>
            <div class="flex items-center justify-between border-t border-slate-800/80 px-3.5 py-2 text-[11px] text-slate-400">
              <span class="flex items-center gap-1.5">
                <Sparkles :size="12" class="text-live" />
                {{ sourceLabel }}
              </span>
              <button
                v-if="currentCover?.source === 'custom'"
                type="button"
                :disabled="busy"
                data-testid="clear-cover-btn"
                class="inline-flex items-center gap-1 text-slate-300 hover:text-white disabled:opacity-45 cursor-pointer"
                @click="handleClearCustom"
              >
                <RotateCcw :size="11" />
                恢复自动识别
              </button>
            </div>
          </div>

          <!-- 快捷键截屏就绪提示条 -->
          <div
            v-if="isArmedForThisGame"
            data-testid="armed-capture-banner"
            class="flex items-center justify-between gap-3 rounded-lg border border-brand/50 bg-brand/15 px-3 py-2.5 text-[11px] text-blue-100"
          >
            <span>
              已就绪：切到游戏（或网页）窗口后按
              <strong class="font-mono text-white">{{ library.armedCapture?.shortcut }}</strong>
              即可自动抓取窗口并弹回裁剪
            </span>
            <button
              type="button"
              data-testid="cancel-hotkey-capture-btn"
              class="shrink-0 rounded border border-blue-400/40 px-2 py-1 text-[11px] text-blue-200 hover:bg-blue-500/20 cursor-pointer"
              @click="handleCancelArmedCapture"
            >
              取消等待
            </button>
          </div>

          <!-- 前代同款：Ctrl+Alt+S 快捷键截前景窗口 + 立即抓桌面画面 -->
          <div class="grid grid-cols-2 gap-2">
            <button
              type="button"
              :disabled="busy"
              data-testid="arm-hotkey-capture-btn"
              class="inline-flex items-center justify-center gap-1.5 rounded-lg bg-brand px-3 py-2 font-semibold text-white hover:bg-blue-500 disabled:opacity-45 cursor-pointer"
              @click="handleArmHotkeyCapture"
            >
              <Keyboard :size="14" />
              {{ isArmedForThisGame ? "等待按 Ctrl+Alt+S..." : "快捷键截屏 (Ctrl+Alt+S)" }}
            </button>

            <button
              type="button"
              :disabled="busy"
              data-testid="capture-screen-now-btn"
              class="inline-flex items-center justify-center gap-1.5 rounded-lg border border-brand/45 bg-brand/15 px-3 py-2 font-semibold text-blue-200 hover:bg-brand/25 disabled:opacity-45 cursor-pointer"
              @click="handleCaptureScreenNow"
            >
              <Loader2 v-if="capturing" :size="14" class="animate-spin" />
              <Camera v-else :size="14" />
              {{ capturing ? "正在抓屏..." : "直接截取当前屏幕" }}
            </button>
          </div>

          <!-- 剪贴板粘贴 / 本地图片 / Steam 官图 -->
          <div class="flex flex-wrap gap-2">
            <button
              type="button"
              :disabled="busy"
              data-testid="paste-cover-btn"
              class="inline-flex flex-1 items-center justify-center gap-1.5 rounded-lg border border-emerald-500/40 bg-guard/15 px-3 py-2 font-medium text-emerald-200 hover:bg-guard/25 disabled:opacity-45 cursor-pointer"
              @click="handlePasteClipboard"
            >
              <ClipboardPaste :size="14" />
              粘贴图片 (Ctrl+V)
            </button>

            <button
              type="button"
              :disabled="busy"
              data-testid="pick-cover-file-btn"
              class="inline-flex flex-1 items-center justify-center gap-1.5 rounded-lg border border-slate-700 bg-elevated px-3 py-2 font-medium text-slate-200 hover:bg-slate-700 disabled:opacity-45 cursor-pointer"
              @click="handlePickLocalFile"
            >
              <ImagePlus :size="14" />
              选择本地图片
            </button>

            <button
              v-if="targetGame.platformSource === 'steam' && targetGame.platformAppId"
              type="button"
              :disabled="busy"
              data-testid="fetch-steam-cover-btn"
              class="inline-flex items-center gap-1.5 rounded-lg border border-slate-700 bg-elevated px-3 py-2 text-slate-200 hover:bg-slate-700 disabled:opacity-45 cursor-pointer"
              @click="handleFetchSteamOfficial"
            >
              <Globe :size="14" class="text-live" />
              Steam 官图
            </button>
          </div>

          <!-- 粘贴网络图片链接 -->
          <div class="space-y-1.5">
            <span class="flex items-center gap-1 text-[11px] text-slate-400">
              <Link2 :size="12" />
              或粘贴在线封面图片链接（DLsite / SteamGridDB / 图床等）
            </span>
            <div class="flex gap-2">
              <input
                v-model="imageUrl"
                type="text"
                data-testid="cover-url-input"
                placeholder="https://..."
                class="min-w-0 flex-1 rounded-lg border border-slate-700 bg-canvas px-3 py-1.5 font-mono text-xs text-white focus:border-brand focus:outline-none"
                @keyup.enter="handleFetchUrl()"
              />
              <button
                type="button"
                :disabled="busy || !imageUrl.trim()"
                data-testid="fetch-cover-url-btn"
                class="rounded-lg border border-slate-700 bg-elevated px-3.5 py-1.5 font-medium text-white hover:bg-slate-700 disabled:opacity-45 cursor-pointer"
                @click="handleFetchUrl()"
              >
                下载应用
              </button>
            </div>
          </div>
        </div>
      </DialogContent>
    </DialogPortal>
  </DialogRoot>

  <CoverCropModal
    v-if="library.pendingCapturedCover"
    :frame="library.pendingCapturedCover.frame"
    :saving="busy"
    @confirm="handleConfirmCrop"
    @recapture="handleRecaptureFromCropper"
    @cancel="library.clearPendingCapturedCover()"
  />
</template>
