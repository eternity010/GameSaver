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
  ClipboardPaste,
  Globe,
  ImagePlus,
  Link2,
  Loader2,
  RotateCcw,
  Scissors,
  Sparkles,
  X,
} from "lucide-vue-next";
import { computed, onUnmounted, ref, watch } from "vue";
import GameCoverThumb from "../../components/GameCoverThumb.vue";
import { useLibraryStore } from "../../stores/library";
import { useToastStore } from "../../stores/toast";
import { extractErrorMessage } from "../../utils/format";

const library = useLibraryStore();
const toast = useToastStore();

const imageUrl = ref("");
const busy = ref(false);
const snipping = ref(false);

const isOpen = computed({
  get: () => Boolean(library.coverPickerGameId),
  set: (v: boolean) => {
    if (!v) library.closeCoverPicker();
  },
});

const targetGame = computed(() =>
  library.coverPickerGameId
    ? library.games.find((g) => g.gameId === library.coverPickerGameId) ?? null
    : null,
);

const currentCover = computed(() =>
  targetGame.value ? library.coversByGameId[targetGame.value.gameId] ?? null : null,
);

const sourceLabel = computed(() => {
  const src = currentCover.value?.source;
  if (src === "custom") return "自定义封面（支持随跨机目录同步）";
  if (src === "steam_cache") return "已自动读取本机 Steam 官图缓存";
  if (src === "game_dir") return "已自动识别游戏目录自带封面/标题图";
  return "默认渐变占位封面";
});

function onWindowPaste(ev: ClipboardEvent) {
  if (!isOpen.value || !targetGame.value || busy.value) return;
  const active = document.activeElement;
  const isTypingUrl =
    active instanceof HTMLInputElement || active instanceof HTMLTextAreaElement;
  const items = Array.from(ev.clipboardData?.items ?? []);
  const hasImageItem = items.some((it) => it.type.startsWith("image/"));
  // 若焦点在链接输入框且剪贴板里是文字链接，保留原生文本粘贴；否则直接读取系统剪贴板截图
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
    }
  },
  { immediate: true },
);

onUnmounted(() => {
  window.removeEventListener("paste", onWindowPaste);
});

async function handleSnipScreenshot() {
  if (!targetGame.value) return;
  busy.value = true;
  snipping.value = true;
  try {
    await library.captureCoverSnip(targetGame.value.gameId);
    toast.push("已截取并保存游戏封面（支持随云目录同步）", "success");
  } catch (err) {
    toast.push(extractErrorMessage(err), "warn", 5000);
  } finally {
    snipping.value = false;
    busy.value = false;
  }
}

async function handlePasteClipboard() {
  if (!targetGame.value) return;
  busy.value = true;
  try {
    await library.setCoverClipboard(targetGame.value.gameId);
    toast.push("已从剪贴板应用游戏封面", "success");
  } catch (err) {
    toast.push(`剪贴板读取失败：${extractErrorMessage(err)}`, "warn", 5000);
  } finally {
    busy.value = false;
  }
}

async function handlePickLocalFile() {
  if (!targetGame.value) return;
  try {
    const picked = await open({
      directory: false,
      multiple: false,
      title: `为「${targetGame.value.displayName}」选择封面图片`,
      filters: [{ name: "图片文件", extensions: ["png", "jpg", "jpeg", "webp", "gif"] }],
    });
    if (typeof picked !== "string" || !picked) return;
    busy.value = true;
    await library.setCoverFile(targetGame.value.gameId, picked);
    toast.push("游戏封面已更新并持久化保存", "success");
  } catch (err) {
    toast.push(`设置封面失败：${extractErrorMessage(err)}`, "error", 5000);
  } finally {
    busy.value = false;
  }
}

async function handleFetchUrl(customUrl?: string) {
  if (!targetGame.value) return;
  const target = (customUrl ?? imageUrl.value).trim();
  if (!target) {
    toast.push("请先输入图片链接", "warn");
    return;
  }
  busy.value = true;
  try {
    await library.setCoverUrl(targetGame.value.gameId, target);
    imageUrl.value = "";
    toast.push("已下载并保存游戏封面", "success");
  } catch (err) {
    toast.push(`拉取网络封面失败：${extractErrorMessage(err)}`, "error", 5000);
  } finally {
    busy.value = false;
  }
}

async function handleFetchSteamOfficial() {
  if (!targetGame.value?.platformAppId) return;
  const url = `https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/${targetGame.value.platformAppId}/header.jpg`;
  await handleFetchUrl(url);
}

async function handleClearCustom() {
  if (!targetGame.value) return;
  busy.value = true;
  try {
    await library.clearCover(targetGame.value.gameId);
    toast.push("已清除自定义封面，恢复自动识别", "info");
  } catch (err) {
    toast.push(`恢复封面失败：${extractErrorMessage(err)}`, "error");
  } finally {
    busy.value = false;
  }
}
</script>

<template>
  <DialogRoot v-model:open="isOpen">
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
              支持直接框选截屏、按 Ctrl+V 粘贴截图、选择本地图或在线链接；封面会安全持久化并随云端目录同步。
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

          <div
            v-if="snipping"
            class="rounded-lg border border-brand/40 bg-brand/10 px-3 py-2 text-[11px] text-blue-200"
          >
            已调起 Windows 框选截屏，请在游戏或网页画面上拖选封面区域（松手即自动设为封面，按 Esc 取消）...
          </div>

          <!-- 截屏与剪贴板主操作（单机封面最常用） -->
          <div class="grid grid-cols-2 gap-2">
            <button
              type="button"
              :disabled="busy"
              data-testid="snip-cover-btn"
              class="inline-flex items-center justify-center gap-1.5 rounded-lg bg-brand px-3.5 py-2 font-semibold text-white hover:bg-blue-500 disabled:opacity-45 cursor-pointer"
              @click="handleSnipScreenshot"
            >
              <Loader2 v-if="snipping" :size="14" class="animate-spin" />
              <Scissors v-else :size="14" />
              {{ snipping ? "等待框选截屏..." : "框选截屏设为封面" }}
            </button>

            <button
              type="button"
              :disabled="busy"
              data-testid="paste-cover-btn"
              class="inline-flex items-center justify-center gap-1.5 rounded-lg border border-emerald-500/40 bg-guard/15 px-3.5 py-2 font-semibold text-emerald-200 hover:bg-guard/25 disabled:opacity-45 cursor-pointer"
              @click="handlePasteClipboard"
            >
              <ClipboardPaste :size="14" />
              粘贴剪贴板截图 (Ctrl+V)
            </button>
          </div>

          <!-- 本地图片 / Steam 官图辅助入口 -->
          <div class="flex flex-wrap gap-2">
            <button
              type="button"
              :disabled="busy"
              data-testid="pick-cover-file-btn"
              class="inline-flex flex-1 items-center justify-center gap-1.5 rounded-lg border border-slate-700 bg-elevated px-3.5 py-2 font-medium text-slate-200 hover:bg-slate-700 disabled:opacity-45 cursor-pointer"
              @click="handlePickLocalFile"
            >
              <ImagePlus :size="14" />
              选择本地图片 (PNG/JPG/WebP)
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
              拉取 Steam 官图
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
</template>
