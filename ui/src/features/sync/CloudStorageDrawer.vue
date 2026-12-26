<script setup lang="ts">
import { open as openDialog } from "@tauri-apps/plugin-dialog";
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
  ArrowRight,
  CheckCircle2,
  FileCode,
  FolderArchive,
  FolderOpen,
  Globe2,
  Loader2,
  Search,
  ShieldCheck,
  Trash2,
  X,
} from "lucide-vue-next";
import { computed, ref, watch } from "vue";
import { bodyExtDeleteVersion } from "../../api/commands";
import type { RemoteCatalogItemView } from "../../api/types";
import { useBodyStore } from "../../stores/bodyStore";
import { useLibraryStore } from "../../stores/library";
import { useSyncStore } from "../../stores/sync";
import { useToastStore } from "../../stores/toast";
import { extractErrorMessage, formatBytes, formatUnixTime } from "../../utils/format";

const props = defineProps<{
  open: boolean;
  remoteId: string;
  initialTab?: "bodies" | "rules";
}>();

const emit = defineEmits<{ "update:open": [val: boolean] }>();

const bodyStore = useBodyStore();
const library = useLibraryStore();
const sync = useSyncStore();
const toast = useToastStore();

const activeTab = ref<"bodies" | "rules">(props.initialTab ?? "bodies");
const searchQuery = ref("");
const deletingKey = ref<string | null>(null);
const confirmDeleteKey = ref<string | null>(null);
const bindingGameId = ref<string | null>(null);

watch(
  () => [props.open, props.initialTab] as const,
  ([isOpen, tab]) => {
    if (isOpen) {
      if (tab) activeTab.value = tab;
      confirmDeleteKey.value = null;
    }
  },
);

const sortedBodies = computed(() => {
  const q = searchQuery.value.trim().toLowerCase();
  return [...bodyStore.cardsForRemote(props.remoteId)]
    .filter(
      (c) => !q || c.displayName.toLowerCase().includes(q) || c.gameId.toLowerCase().includes(q),
    )
    .sort((a, b) => b.latestArchiveBytes - a.latestArchiveBytes);
});

const sortedCatalog = computed(() => {
  const q = searchQuery.value.trim().toLowerCase();
  return [...sync.remoteCatalog]
    .filter(
      (c) => !q || c.displayName.toLowerCase().includes(q) || c.gameId.toLowerCase().includes(q),
    )
    .sort((a, b) => {
      const aUn = a.localMatchedGameId ? 1 : 0;
      const bUn = b.localMatchedGameId ? 1 : 0;
      return aUn !== bUn ? aUn - bUn : a.displayName.localeCompare(b.displayName);
    });
});

async function handleDeleteVersion(gameId: string, versionId: string) {
  const key = `${gameId}:${versionId}`;
  if (confirmDeleteKey.value !== key) {
    confirmDeleteKey.value = key;
    return;
  }
  deletingKey.value = key;
  try {
    await bodyExtDeleteVersion(props.remoteId, gameId, versionId);
    bodyStore.removeVersionLocally(props.remoteId, gameId, versionId);
    confirmDeleteKey.value = null;
    toast.push("已删除该云端本体版本并释放网盘空间", "info");
  } catch (err) {
    toast.push(`删除云端版本失败：${extractErrorMessage(err)}`, "error");
  } finally {
    deletingKey.value = null;
  }
}

async function bindWithTarget(item: RemoteCatalogItemView, localTargetPath: string | null) {
  bindingGameId.value = item.gameId;
  try {
    const rep = await sync.bindRemoteGame(props.remoteId, item.gameId, {
      localTargetPath,
      applyRule: true,
      restoreSaves: true,
    });
    await library.loadGames();
    const parts: string[] = [];
    if (rep.registeredNew) parts.push("已绑定并注册到本机");
    if (rep.ruleApplied) parts.push("已导入云端规则");
    if (rep.savesRestored) parts.push("已恢复云端最新存档");
    toast.push(`${item.displayName}：${parts.join("，") || "已同步"}`, "success");
  } catch (err) {
    toast.push(`规则/目录绑定失败：${extractErrorMessage(err)}`, "error");
  } finally {
    bindingGameId.value = null;
  }
}

async function pickLocalTarget(item: RemoteCatalogItemView, directory: boolean) {
  try {
    const picked = await openDialog({
      directory,
      multiple: false,
      title: directory
        ? `为「${item.displayName}」选择本机安装目录`
        : `为「${item.displayName}」选择本机启动程序 (.exe)`,
      ...(directory ? {} : { filters: [{ name: "可执行文件", extensions: ["exe"] }] }),
    });
    if (typeof picked === "string" && picked) {
      await bindWithTarget(item, picked);
    }
  } catch (err) {
    toast.push(`选择路径失败：${extractErrorMessage(err)}`, "error");
  }
}

function openGameInLibrary(gameId: string) {
  emit("update:open", false);
  library.selectGame(gameId);
}
</script>

<template>
  <DialogRoot :open="open" @update:open="emit('update:open', $event)">
    <DialogPortal>
      <DialogOverlay class="fixed inset-0 z-40 bg-black/70 backdrop-blur-xs" />
      <DialogContent
        data-testid="cloud-storage-drawer"
        class="fixed right-0 top-0 z-50 flex h-screen w-full max-w-2xl flex-col border-l border-slate-700/90 bg-surface shadow-2xl focus:outline-none"
      >
        <div class="flex items-start justify-between gap-3 border-b border-slate-800 px-5 py-4">
          <div>
            <DialogTitle class="text-base font-semibold text-white">
              云端本体空间与跨机规则明细
            </DialogTitle>
            <DialogDescription class="mt-0.5 text-xs text-slate-400">
              按体积清理网盘中的旧本体版本，或手动为本机游戏覆盖应用跨机存档规则。
            </DialogDescription>
          </div>
          <DialogClose
            class="rounded-lg p-1.5 text-slate-400 hover:bg-elevated hover:text-white cursor-pointer"
            aria-label="关闭明细抽屉"
          >
            <X :size="16" />
          </DialogClose>
        </div>

        <div class="flex flex-wrap items-center justify-between gap-2 border-b border-slate-800 px-5 py-3 text-xs">
          <div class="inline-flex gap-1 rounded-lg bg-canvas p-1">
            <button
              type="button"
              data-testid="drawer-tab-bodies"
              :class="[
                'inline-flex items-center gap-1.5 rounded-md px-3 py-1 font-medium cursor-pointer',
                activeTab === 'bodies' ? 'bg-elevated text-white' : 'text-slate-400 hover:text-slate-200',
              ]"
              @click="activeTab = 'bodies'"
            >
              <FolderArchive :size="12" />
              云端本体空间 ({{ bodyStore.cardsForRemote(remoteId).length }})
            </button>
            <button
              type="button"
              data-testid="drawer-tab-rules"
              :class="[
                'inline-flex items-center gap-1.5 rounded-md px-3 py-1 font-medium cursor-pointer',
                activeTab === 'rules' ? 'bg-elevated text-white' : 'text-slate-400 hover:text-slate-200',
              ]"
              @click="activeTab = 'rules'"
            >
              <Globe2 :size="12" />
              跨机规则清单 ({{ sync.remoteCatalog.length }})
            </button>
          </div>

          <div class="relative w-52">
            <Search :size="12" class="pointer-events-none absolute left-2.5 top-1/2 -translate-y-1/2 text-slate-500" />
            <input
              v-model="searchQuery"
              data-testid="drawer-search-input"
              type="text"
              placeholder="筛选游戏名或 ID..."
              class="w-full rounded-md border border-slate-700 bg-canvas py-1.5 pl-7 pr-2.5 text-xs text-white placeholder:text-slate-500 focus:border-brand focus:outline-none"
            />
          </div>
        </div>

        <div class="flex-1 overflow-y-auto p-5 text-xs">
          <!-- Tab 1: 云端本体体积排行与旧版本清理 -->
          <div v-if="activeTab === 'bodies'" class="space-y-2.5">
            <div
              v-if="!sortedBodies.length"
              class="rounded-lg border border-dashed border-slate-800 bg-canvas p-8 text-center text-slate-500"
            >
              当前云端暂无单机本体包记录。
            </div>
            <div
              v-for="card in sortedBodies"
              :key="card.gameId"
              :data-testid="`drawer-body-row-${card.gameId}`"
              class="rounded-lg border border-slate-800 bg-canvas p-3"
            >
              <div class="flex items-center justify-between gap-2">
                <div class="min-w-0">
                  <div class="flex items-center gap-2">
                    <span class="truncate font-semibold text-white">{{ card.displayName }}</span>
                    <span class="rounded bg-elevated px-1.5 py-0.5 font-mono text-[10px] text-slate-400">
                      {{ card.versionCount }} 个版本
                    </span>
                  </div>
                  <div class="mt-0.5 font-mono text-[10px] text-slate-500">
                    {{ card.gameId }} · 最新包 {{ formatBytes(card.latestArchiveBytes) }}
                  </div>
                </div>
                <button
                  type="button"
                  class="inline-flex items-center gap-1 rounded-md border border-slate-700 bg-surface px-2.5 py-1 text-[11px] text-slate-200 hover:bg-elevated cursor-pointer"
                  @click="openGameInLibrary(card.gameId)"
                >
                  去游戏库
                  <ArrowRight :size="11" />
                </button>
              </div>
              <div class="mt-2 space-y-1 border-t border-slate-800/70 pt-2">
                <div
                  v-for="ver in card.versions"
                  :key="ver.version_id"
                  class="flex items-center justify-between gap-2 rounded bg-surface/70 px-2.5 py-1.5 text-[11px]"
                >
                  <div class="min-w-0 truncate text-slate-300">
                    <span class="font-mono text-slate-400">{{ ver.version_id.slice(0, 12) }}</span>
                    · {{ formatBytes(ver.archive_bytes) }} · {{ ver.file_count }} 文件 ·
                    {{ formatUnixTime(ver.created_at) }}
                  </div>
                  <button
                    type="button"
                    :data-testid="`drawer-delete-ver-${card.gameId}-${ver.version_id}`"
                    :disabled="deletingKey === `${card.gameId}:${ver.version_id}`"
                    class="inline-flex shrink-0 items-center gap-1 rounded px-2 py-0.5 text-[10px] font-medium text-rose-300 hover:bg-rose-500/20 disabled:opacity-45 cursor-pointer"
                    @click="handleDeleteVersion(card.gameId, ver.version_id)"
                  >
                    <Trash2 :size="10" />
                    {{ confirmDeleteKey === `${card.gameId}:${ver.version_id}` ? "确认删除" : "删除" }}
                  </button>
                </div>
              </div>
            </div>
          </div>

          <!-- Tab 2: 跨机规则对齐明细 -->
          <div v-else class="divide-y divide-slate-800 rounded-lg border border-slate-800 bg-canvas">
            <div
              v-if="!sortedCatalog.length"
              class="p-8 text-center text-slate-500"
            >
              暂无云端规则清单，请先在云同步页点击「一键同步云端库」。
            </div>
            <div
              v-for="item in sortedCatalog"
              :key="item.gameId"
              :data-testid="`remote-catalog-item-${item.gameId}`"
              class="flex flex-wrap items-center justify-between gap-2 px-3.5 py-2.5"
            >
              <div class="min-w-0 flex-1">
                <div class="flex flex-wrap items-center gap-1.5">
                  <span class="truncate font-medium text-white">{{ item.displayName }}</span>
                  <span v-if="item.hasRule" class="inline-flex items-center gap-0.5 rounded-full bg-guard/15 px-1.5 py-0.5 text-[10px] text-guard">
                    <ShieldCheck :size="10" /> {{ item.ruleSource ?? "含规则" }}
                  </span>
                  <span v-if="item.localMatchedGameId" class="inline-flex items-center gap-0.5 rounded-full bg-brand/15 px-1.5 py-0.5 text-[10px] text-blue-300">
                    <CheckCircle2 :size="10" /> 已关联
                  </span>
                </div>
                <div class="mt-0.5 text-[10px] text-slate-500">
                  {{ item.fromDeviceName }} · {{ item.activeBranch }} · {{ formatUnixTime(item.updatedAt) }}
                </div>
              </div>
              <div class="flex shrink-0 items-center gap-1.5">
                <template v-if="item.localMatchedGameId">
                  <button
                    v-if="item.hasRule"
                    type="button"
                    :disabled="bindingGameId === item.gameId"
                    :data-testid="`apply-remote-rule-btn-${item.gameId}`"
                    class="inline-flex items-center gap-1 rounded border border-slate-700 bg-elevated px-2 py-1 text-[11px] text-slate-200 hover:bg-slate-700 cursor-pointer"
                    @click="bindWithTarget(item, null)"
                  >
                    <Loader2 v-if="bindingGameId === item.gameId" :size="11" class="animate-spin" />
                    {{ item.localHasRule ? "覆盖规则" : "导入规则" }}
                  </button>
                  <button
                    type="button"
                    class="rounded border border-slate-700 bg-surface px-2 py-1 text-[11px] text-slate-300 hover:bg-elevated cursor-pointer"
                    @click="openGameInLibrary(item.localMatchedGameId)"
                  >
                    工作台
                  </button>
                </template>
                <template v-else>
                  <button
                    type="button"
                    :disabled="bindingGameId === item.gameId"
                    :data-testid="`bind-exe-btn-${item.gameId}`"
                    class="inline-flex items-center gap-1 rounded bg-guard px-2 py-1 text-[11px] font-semibold text-slate-950 hover:bg-emerald-400 cursor-pointer"
                    @click="pickLocalTarget(item, false)"
                  >
                    <FileCode :size="11" /> 选 .exe
                  </button>
                  <button
                    type="button"
                    :disabled="bindingGameId === item.gameId"
                    :data-testid="`bind-dir-btn-${item.gameId}`"
                    class="inline-flex items-center gap-1 rounded border border-slate-700 bg-elevated px-2 py-1 text-[11px] text-slate-200 hover:bg-slate-700 cursor-pointer"
                    @click="pickLocalTarget(item, true)"
                  >
                    <FolderOpen :size="11" class="text-amber-300" /> 选目录
                  </button>
                </template>
              </div>
            </div>
          </div>
        </div>
      </DialogContent>
    </DialogPortal>
  </DialogRoot>
</template>
