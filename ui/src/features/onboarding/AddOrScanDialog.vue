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
  TabsContent,
  TabsList,
  TabsRoot,
  TabsTrigger,
} from "reka-ui";
import {
  Check,
  FileCode,
  FileDown,
  FolderOpen,
  FolderSearch,
  Loader2,
  ShieldCheck,
  Sparkles,
  X,
} from "lucide-vue-next";
import { ref, watch } from "vue";
import type { RegisterGameInput, ScannedGamePreview } from "../../api/types";
import { useLibraryStore } from "../../stores/library";
import { useToastStore } from "../../stores/toast";
import { extractErrorMessage } from "../../utils/format";

const library = useLibraryStore();
const toast = useToastStore();

const activeTab = ref<"scan" | "single">("single");
const scanPath = ref("");
const singlePath = ref("");
const scanning = ref(false);
const registering = ref(false);
const results = ref<ScannedGamePreview[]>([]);
const selectedIds = ref<Set<string>>(new Set());

function applyResults(found: ScannedGamePreview[]) {
  results.value = found;
  selectedIds.value = new Set(found.map((r) => r.suggestedGameId));
}

async function probeDroppedPaths(paths: string[]) {
  if (!paths.length) return;
  activeTab.value = "single";
  if (paths.length === 1) {
    singlePath.value = paths[0];
  }
  scanning.value = true;
  try {
    const found = await library.probePaths(paths);
    applyResults(found);
    toast.push(`已通过拖放识别到 ${found.length} 款游戏`, "success");
  } catch (err) {
    toast.push(`拖放识别失败：${extractErrorMessage(err)}`, "error");
  } finally {
    scanning.value = false;
  }
}

watch(
  () => [library.scanDialogOpen, library.pendingDroppedPaths.length] as const,
  ([isOpen, count]) => {
    if (isOpen && count > 0) {
      const paths = library.consumeDroppedPaths();
      void probeDroppedPaths(paths);
    }
  },
  { immediate: true },
);

async function runBatchScan() {
  if (!scanPath.value.trim()) return;
  scanning.value = true;
  try {
    applyResults(await library.scanDirectory(scanPath.value.trim()));
  } catch (err) {
    toast.push(`扫描失败：${extractErrorMessage(err)}`, "error");
  } finally {
    scanning.value = false;
  }
}

async function runSingleProbe() {
  if (!singlePath.value.trim()) return;
  scanning.value = true;
  try {
    const preview = await library.probeSingle(singlePath.value.trim());
    applyResults([preview]);
  } catch (err) {
    toast.push(`识别失败：${extractErrorMessage(err)}`, "error");
  } finally {
    scanning.value = false;
  }
}

async function pickScanDir() {
  try {
    const picked = await open({ directory: true, multiple: false, title: "选择游戏库 / 合集根目录" });
    if (typeof picked === "string" && picked) {
      scanPath.value = picked;
      await runBatchScan();
    }
  } catch (err) {
    toast.push(`打开目录选择器失败：${extractErrorMessage(err)}`, "error");
  }
}

async function pickSingleExe() {
  try {
    const picked = await open({
      directory: false,
      multiple: true,
      title: "选择游戏启动程序 (.exe)",
      filters: [{ name: "游戏可执行文件", extensions: ["exe"] }],
    });
    if (Array.isArray(picked) && picked.length) {
      await probeDroppedPaths(picked);
    } else if (typeof picked === "string" && picked) {
      singlePath.value = picked;
      await runSingleProbe();
    }
  } catch (err) {
    toast.push(`打开文件选择器失败：${extractErrorMessage(err)}`, "error");
  }
}

async function pickSingleDir() {
  try {
    const picked = await open({ directory: true, multiple: false, title: "选择单个游戏目录" });
    if (typeof picked === "string" && picked) {
      singlePath.value = picked;
      await runSingleProbe();
    }
  } catch (err) {
    toast.push(`打开目录选择器失败：${extractErrorMessage(err)}`, "error");
  }
}

function toggleSelect(id: string) {
  const next = new Set(selectedIds.value);
  if (next.has(id)) next.delete(id);
  else next.add(id);
  selectedIds.value = next;
}

async function submitRegister() {
  const chosen = results.value.filter((r) => selectedIds.value.has(r.suggestedGameId));
  if (!chosen.length) return;
  registering.value = true;
  try {
    const payload: RegisterGameInput[] = chosen.map((item) => ({
      gameId: item.suggestedGameId,
      displayName: item.displayName,
      installRoot: item.installRoot,
      executableRel: item.executableRel,
      platformSource: item.platformSource,
      platformAppId: item.platformAppId,
      initialRule: item.recognition.direct_activate ? item.recognition.rule : null,
    }));
    await library.registerGamesBatch(payload);
    toast.push(`已零拷贝纳管 ${payload.length} 款游戏`, "success");
    library.scanDialogOpen = false;
    results.value = [];
  } catch (err) {
    toast.push(`注册失败：${extractErrorMessage(err)}`, "error");
  } finally {
    registering.value = false;
  }
}
</script>

<template>
  <DialogRoot v-model:open="library.scanDialogOpen">
    <DialogPortal>
      <DialogOverlay class="fixed inset-0 z-40 bg-black/70 backdrop-blur-xs" />
      <DialogContent
        class="fixed left-1/2 top-1/2 z-50 flex max-h-[84vh] w-full max-w-2xl -translate-x-1/2 -translate-y-1/2 flex-col rounded-xl border border-slate-700/80 bg-surface shadow-2xl focus:outline-none"
      >
        <div class="flex items-center justify-between border-b border-slate-800 px-5 py-4">
          <div>
            <DialogTitle class="text-base font-semibold text-white">
              零拷贝添加 / 扫描游戏
            </DialogTitle>
            <DialogDescription class="mt-0.5 text-xs text-slate-400">
              原地索引不复制本体；支持直接拖入 .exe 启动文件或文件夹，L0/L1 命中即直接受保护。
            </DialogDescription>
          </div>
          <DialogClose
            class="rounded-md p-1 text-slate-400 hover:bg-elevated hover:text-white cursor-pointer"
            aria-label="关闭"
          >
            <X :size="18" />
          </DialogClose>
        </div>

        <TabsRoot v-model="activeTab" class="flex flex-1 flex-col overflow-hidden p-5">
          <TabsList class="mb-4 flex gap-1 rounded-lg bg-canvas p-1">
            <TabsTrigger
              value="single"
              class="flex-1 rounded-md px-3 py-1.5 text-xs font-medium text-slate-400 data-[state=active]:bg-elevated data-[state=active]:text-white cursor-pointer"
            >
              拖放 / 选择启动文件或单游戏目录
            </TabsTrigger>
            <TabsTrigger
              value="scan"
              class="flex-1 rounded-md px-3 py-1.5 text-xs font-medium text-slate-400 data-[state=active]:bg-elevated data-[state=active]:text-white cursor-pointer"
            >
              一键扫描游戏库 / 合集目录
            </TabsTrigger>
          </TabsList>

          <TabsContent value="single" class="space-y-3">
            <!-- 醒目拖放提示区 + 原生选择按钮 -->
            <div
              class="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-dashed border-slate-700 bg-canvas/70 px-4 py-3 text-xs"
            >
              <div class="flex items-center gap-2.5 text-slate-300">
                <FileDown :size="16" class="shrink-0 text-brand" />
                <span>可直接从资源管理器把游戏 <code class="text-white">.exe</code> 或目录拖入窗口任意位置</span>
              </div>
              <div class="flex items-center gap-2">
                <button
                  type="button"
                  :disabled="scanning"
                  class="inline-flex items-center gap-1 rounded-md border border-slate-700 bg-elevated px-2.5 py-1.5 text-[11px] font-medium text-slate-200 hover:bg-slate-700 cursor-pointer"
                  @click="pickSingleExe"
                >
                  <FileCode :size="12" class="text-live" />
                  选择 .exe
                </button>
                <button
                  type="button"
                  :disabled="scanning"
                  class="inline-flex items-center gap-1 rounded-md border border-slate-700 bg-elevated px-2.5 py-1.5 text-[11px] font-medium text-slate-200 hover:bg-slate-700 cursor-pointer"
                  @click="pickSingleDir"
                >
                  <FolderOpen :size="12" class="text-amber-300" />
                  选择目录
                </button>
              </div>
            </div>

            <div class="flex gap-2">
              <input
                v-model="singlePath"
                type="text"
                placeholder="或粘贴单个游戏目录 / .exe 路径，如 E:\Steam\steamapps\common\Probably Stolen\Probably Stolen.exe"
                class="flex-1 rounded-lg border border-slate-700 bg-canvas px-3 py-2 text-xs text-slate-100 placeholder:text-slate-500 focus:border-brand focus:outline-none"
                @keyup.enter="runSingleProbe"
              />
              <button
                type="button"
                :disabled="scanning"
                class="flex items-center gap-1.5 rounded-lg bg-brand px-4 py-2 text-xs font-semibold text-white hover:bg-blue-500 disabled:opacity-50 cursor-pointer"
                @click="runSingleProbe"
              >
                <Loader2 v-if="scanning" :size="14" class="animate-spin" />
                探查
              </button>
            </div>
          </TabsContent>

          <TabsContent value="scan" class="space-y-3">
            <div class="flex gap-2">
              <input
                v-model="scanPath"
                type="text"
                placeholder="输入 SteamLibrary 或本地游戏根目录，如 D:\SteamLibrary"
                class="flex-1 rounded-lg border border-slate-700 bg-canvas px-3 py-2 text-xs text-slate-100 placeholder:text-slate-500 focus:border-brand focus:outline-none"
                @keyup.enter="runBatchScan"
              />
              <button
                type="button"
                :disabled="scanning"
                class="flex items-center gap-1 rounded-lg border border-slate-700 bg-elevated px-3 py-2 text-xs text-slate-200 hover:bg-slate-700 cursor-pointer"
                @click="pickScanDir"
              >
                <FolderOpen :size="14" />
                浏览
              </button>
              <button
                type="button"
                :disabled="scanning"
                class="flex items-center gap-1.5 rounded-lg bg-brand px-4 py-2 text-xs font-semibold text-white hover:bg-blue-500 disabled:opacity-50 cursor-pointer"
                @click="runBatchScan"
              >
                <Loader2 v-if="scanning" :size="14" class="animate-spin" />
                <FolderSearch v-else :size="14" />
                扫描
              </button>
            </div>
          </TabsContent>

          <div
            v-if="results.length"
            class="mt-4 flex-1 space-y-2 overflow-y-auto rounded-lg border border-slate-800 bg-canvas p-3"
          >
            <label
              v-for="item in results"
              :key="item.suggestedGameId"
              class="flex cursor-pointer items-center justify-between gap-3 rounded-lg border border-slate-800/80 bg-surface px-3 py-2.5 hover:border-slate-700"
            >
              <div class="flex min-w-0 items-center gap-3">
                <input
                  type="checkbox"
                  :checked="selectedIds.has(item.suggestedGameId)"
                  class="h-4 w-4 accent-blue-500"
                  @change="toggleSelect(item.suggestedGameId)"
                />
                <div class="min-w-0">
                  <div class="truncate text-xs font-semibold text-white">
                    {{ item.displayName }}
                  </div>
                  <div class="truncate text-[11px] text-slate-500">
                    {{ item.executableRel }} · {{ item.installRoot }}
                  </div>
                  <div class="mt-0.5 truncate font-mono text-[10px] text-slate-500">
                    ID: {{ item.suggestedGameId }} · {{ item.identityDetail }}
                  </div>
                </div>
              </div>

              <span
                v-if="item.recognition.direct_activate"
                class="inline-flex shrink-0 items-center gap-1 rounded-full bg-guard/15 px-2.5 py-1 text-[11px] font-medium text-guard"
              >
                <ShieldCheck :size="12" />
                {{ item.recognition.tier === "l0_manifest" ? "L0 知识库直通" : "L1 引擎直通" }}
                ({{ item.recognition.confidence }}%)
              </span>
              <span
                v-else
                class="inline-flex shrink-0 items-center gap-1 rounded-full bg-live/15 px-2.5 py-1 text-[11px] font-medium text-live"
              >
                <Sparkles :size="12" />
                首次游玩自动学习
              </span>
            </label>
          </div>
        </TabsRoot>

        <div class="flex items-center justify-end gap-2 border-t border-slate-800 px-5 py-3">
          <DialogClose
            class="rounded-lg border border-slate-700 px-3.5 py-1.5 text-xs text-slate-300 hover:bg-elevated cursor-pointer"
          >
            取消
          </DialogClose>
          <button
            type="button"
            :disabled="!selectedIds.size || registering"
            class="flex items-center gap-1.5 rounded-lg bg-guard px-4 py-1.5 text-xs font-semibold text-slate-950 hover:bg-emerald-400 disabled:opacity-40 cursor-pointer"
            @click="submitRegister"
          >
            <Check :size="14" />
            零拷贝纳管已选 ({{ selectedIds.size }})
          </button>
        </div>
      </DialogContent>
    </DialogPortal>
  </DialogRoot>
</template>
