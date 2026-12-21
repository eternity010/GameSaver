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
import { FilePlus2, FolderOpen, KeyRound, Plus, Save, Trash2, X } from "lucide-vue-next";
import { ref, watch } from "vue";
import type { FileScopePolicy, ScopeRule } from "../../api/types";
import { useLibraryStore } from "../../stores/library";
import { useToastStore } from "../../stores/toast";
import { useVaultStore } from "../../stores/vault";
import { extractErrorMessage } from "../../utils/format";

interface FileScopeDraft {
  kind: "file";
  id: string;
  root: string;
  policy: FileScopePolicy;
  includeText: string;
  excludeText: string;
  maxFileBytes?: number;
  maxFileCount?: number;
}

interface RegistryScopeDraft {
  kind: "registry";
  id: string;
  root: string;
  includeValues?: string[];
  excludeValuesText: string;
  excludeSubkeys?: string[];
}

type ScopeDraft = FileScopeDraft | RegistryScopeDraft;

const DEFAULT_EXCLUDE_LINES = [
  "**/*.log",
  "**/gamelog*.txt",
  "**/*.tmp",
  "**/*.dmp",
  "**/steam_autocloud.vdf",
].join("\n");

const library = useLibraryStore();
const vault = useVaultStore();
const toast = useToastStore();

const drafts = ref<ScopeDraft[]>([]);
const saving = ref(false);

function nextUniqueScopeId(prefix: string): string {
  const used = new Set(drafts.value.map((d) => d.id.trim().toLowerCase()));
  let idx = 1;
  while (used.has(`${prefix}-${idx}`)) {
    idx += 1;
  }
  return `${prefix}-${idx}`;
}

function makeEmptyFileDraft(id?: string): FileScopeDraft {
  return {
    kind: "file",
    id: id ?? nextUniqueScopeId("manual-file"),
    root: "",
    policy: "whole_subtree",
    includeText: "",
    excludeText: DEFAULT_EXCLUDE_LINES,
  };
}

function makeEmptyRegistryDraft(id?: string): RegistryScopeDraft {
  return {
    kind: "registry",
    id: id ?? nextUniqueScopeId("manual-reg"),
    root: "<hkcu>\\Software\\",
    excludeValuesText: "",
  };
}

function parseLines(text: string): string[] {
  return text
    .split(/\r?\n/)
    .map((s) => s.trim())
    .filter(Boolean);
}

watch(
  () => vault.ruleEditorOpen,
  (isOpen) => {
    if (!isOpen) return;
    const existing = vault.activeRule?.scopes ?? [];
    if (existing.length > 0) {
      drafts.value = existing.map((s) =>
        s.kind === "file"
          ? {
              kind: "file",
              id: s.id,
              root: s.root,
              policy: s.policy,
              includeText: (s.include ?? []).join("\n"),
              excludeText: (s.exclude ?? []).join("\n"),
              maxFileBytes: s.max_file_bytes,
              maxFileCount: s.max_file_count,
            }
          : {
              kind: "registry",
              id: s.id,
              root: s.root,
              includeValues: s.include_values ? [...s.include_values] : undefined,
              excludeValuesText: (s.exclude_values ?? []).join("\n"),
              excludeSubkeys: s.exclude_subkeys ? [...s.exclude_subkeys] : undefined,
            },
      );
    } else {
      drafts.value = [makeEmptyFileDraft("manual-file-1")];
    }
  },
);

function addFileScope() {
  drafts.value.push(makeEmptyFileDraft());
}

function addRegistryScope() {
  drafts.value.push(makeEmptyRegistryDraft());
}

function removeScope(idx: number) {
  drafts.value.splice(idx, 1);
}

async function browseFolder(draft: FileScopeDraft) {
  try {
    const picked = await open({ directory: true, multiple: false, title: "选择游戏存档目录" });
    if (typeof picked === "string" && picked) {
      draft.root = picked;
    }
  } catch (err) {
    toast.push(`打开目录选择器失败：${extractErrorMessage(err)}`, "error");
  }
}

async function browseFiles(draft: FileScopeDraft) {
  try {
    const picked = await open({ directory: false, multiple: true, title: "选择一个或多个存档文件" });
    const list = Array.isArray(picked) ? picked : typeof picked === "string" && picked ? [picked] : [];
    if (!list.length) return;
    const first = list[0];
    const sepIdx = Math.max(first.lastIndexOf("\\"), first.lastIndexOf("/"));
    if (sepIdx > 0) {
      draft.root = first.slice(0, sepIdx);
      const basePrefix = draft.root.toLowerCase();
      const relNames = list.map((full) => {
        const normalized = full.replace(/\//g, "\\");
        if (normalized.toLowerCase().startsWith(basePrefix.replace(/\//g, "\\") + "\\")) {
          return normalized.slice(basePrefix.length + 1).replace(/\\/g, "/");
        }
        const i = Math.max(full.lastIndexOf("\\"), full.lastIndexOf("/"));
        return i >= 0 ? full.slice(i + 1) : full;
      });
      draft.policy = "explicit_files";
      draft.includeText = relNames.join("\n");
    }
  } catch (err) {
    toast.push(`打开文件选择器失败：${extractErrorMessage(err)}`, "error");
  }
}

async function handleSave() {
  if (!vault.game) return;
  if (!drafts.value.length) {
    toast.push("请至少保留一条存档目录或注册表规则", "warn");
    return;
  }

  const gameId = vault.game.game_id;
  const scopes: ScopeRule[] = drafts.value.map((d) =>
    d.kind === "file"
      ? {
          kind: "file",
          id: d.id,
          root: d.root.trim(),
          policy: d.policy,
          include: parseLines(d.includeText),
          exclude: parseLines(d.excludeText),
          ...(d.maxFileBytes !== undefined ? { max_file_bytes: d.maxFileBytes } : {}),
          ...(d.maxFileCount !== undefined ? { max_file_count: d.maxFileCount } : {}),
        }
      : {
          kind: "registry",
          id: d.id,
          root: d.root.trim(),
          include_values: d.includeValues ?? [],
          exclude_values: parseLines(d.excludeValuesText),
          exclude_subkeys: d.excludeSubkeys ?? [],
        },
  );

  saving.value = true;
  try {
    const saved = await vault.saveManualRule(gameId, scopes);
    await library.loadGames();
    toast.push(`已启用手动存档规则（共 ${saved.scopes.length} 条作用域，路径已自动标准化）`, "success", 4500);
  } catch (err) {
    toast.push(`保存规则失败：${extractErrorMessage(err)}`, "error", 5000);
  } finally {
    saving.value = false;
  }
}
</script>

<template>
  <DialogRoot v-model:open="vault.ruleEditorOpen">
    <DialogPortal>
      <DialogOverlay class="fixed inset-0 z-40 bg-black/70 backdrop-blur-xs" />
      <DialogContent
        data-testid="rule-editor-dialog"
        class="fixed left-1/2 top-1/2 z-50 flex max-h-[85vh] w-full max-w-2xl -translate-x-1/2 -translate-y-1/2 flex-col rounded-xl border border-slate-700 bg-surface shadow-2xl focus:outline-none"
      >
        <div class="flex items-center justify-between border-b border-slate-800 px-5 py-4">
          <div>
            <DialogTitle class="text-base font-semibold text-white">
              手动配置存档规则 · {{ vault.game?.display_name }}
            </DialogTitle>
            <DialogDescription class="mt-0.5 text-xs text-slate-400">
              支持直接填游戏目录相对路径（如 GameSave、www/save）或选绝对路径，保存时自动转换为跨机变量（&lt;gameRoot&gt; / &lt;winAppData&gt; 等）。
            </DialogDescription>
          </div>
          <DialogClose
            class="rounded-md p-1 text-slate-400 hover:bg-elevated hover:text-white cursor-pointer"
            aria-label="关闭"
          >
            <X :size="18" />
          </DialogClose>
        </div>

        <div class="flex-1 space-y-3 overflow-y-auto p-5 text-xs">
          <div
            v-for="(draft, idx) in drafts"
            :key="`${draft.kind}-${idx}`"
            class="space-y-3 rounded-xl border border-slate-800 bg-canvas p-4"
          >
            <div class="flex items-center justify-between gap-2">
              <span class="flex items-center gap-1.5 font-semibold text-slate-200">
                <FolderOpen v-if="draft.kind === 'file'" :size="14" class="text-brand" />
                <KeyRound v-else :size="14" class="text-warn" />
                {{ draft.kind === "file" ? `存档目录规则 #${idx + 1}` : `HKCU 注册表规则 #${idx + 1}` }}
              </span>
              <button
                type="button"
                class="inline-flex items-center gap-1 rounded px-2 py-1 text-[11px] text-slate-400 hover:bg-danger/15 hover:text-rose-300 cursor-pointer"
                @click="removeScope(idx)"
              >
                <Trash2 :size="12" />
                删除
              </button>
            </div>

            <template v-if="draft.kind === 'file'">
              <div class="flex flex-wrap gap-2">
                <input
                  v-model="draft.root"
                  type="text"
                  :data-testid="`rule-file-root-input-${idx}`"
                  placeholder="例如：GameSave、www/save、<gameRoot>/SaveData 或绝对路径"
                  class="min-w-0 flex-1 rounded-lg border border-slate-700 bg-surface px-3 py-1.5 font-mono text-xs text-white focus:border-brand focus:outline-none"
                />
                <button
                  type="button"
                  class="inline-flex items-center gap-1 rounded-lg border border-slate-700 bg-elevated px-2.5 py-1.5 text-[11px] text-slate-200 hover:bg-slate-700 cursor-pointer"
                  @click="browseFolder(draft)"
                >
                  <FolderOpen :size="12" class="text-amber-300" />
                  选目录
                </button>
                <button
                  type="button"
                  class="inline-flex items-center gap-1 rounded-lg border border-slate-700 bg-elevated px-2.5 py-1.5 text-[11px] text-slate-200 hover:bg-slate-700 cursor-pointer"
                  @click="browseFiles(draft)"
                >
                  <FilePlus2 :size="12" class="text-live" />
                  选文件
                </button>
              </div>

              <div class="grid gap-3 sm:grid-cols-2">
                <label class="space-y-1">
                  <span class="text-[11px] text-slate-400">匹配策略</span>
                  <select
                    v-model="draft.policy"
                    class="w-full rounded-lg border border-slate-700 bg-surface px-2.5 py-1.5 text-xs text-white focus:border-brand focus:outline-none"
                  >
                    <option value="whole_subtree">整个目录（推荐）</option>
                    <option value="include_globs">按通配符筛选 (include)</option>
                    <option value="explicit_files">仅指定文件列表</option>
                  </select>
                </label>

                <label v-if="draft.policy !== 'whole_subtree'" class="space-y-1">
                  <span class="text-[11px] text-slate-400">包含文件/通配符（每行一条）</span>
                  <textarea
                    v-model="draft.includeText"
                    rows="2"
                    placeholder="例如：*.sav 或 save01.dat"
                    class="w-full rounded-lg border border-slate-700 bg-surface px-2.5 py-1.5 font-mono text-[11px] text-emerald-300 focus:border-brand focus:outline-none"
                  />
                </label>
              </div>

              <label class="block space-y-1">
                <span class="text-[11px] text-slate-400">排除噪音模式（每行一条，可选）</span>
                <textarea
                  v-model="draft.excludeText"
                  rows="2"
                  placeholder="**/*.log"
                  class="w-full rounded-lg border border-slate-700 bg-surface px-2.5 py-1.5 font-mono text-[11px] text-slate-300 focus:border-brand focus:outline-none"
                />
              </label>
            </template>

            <template v-else>
              <label class="block space-y-1">
                <span class="text-[11px] text-slate-400">注册表路径（支持直接粘贴 HKCU\Software\...）</span>
                <input
                  v-model="draft.root"
                  type="text"
                  placeholder="例如：HKCU\Software\Company\GameName"
                  class="w-full rounded-lg border border-slate-700 bg-surface px-3 py-1.5 font-mono text-xs text-white focus:border-brand focus:outline-none"
                />
              </label>
              <label class="block space-y-1">
                <span class="text-[11px] text-slate-400">排除键名（每行一条，可选）</span>
                <textarea
                  v-model="draft.excludeValuesText"
                  rows="2"
                  placeholder="Screenmanager *"
                  class="w-full rounded-lg border border-slate-700 bg-surface px-2.5 py-1.5 font-mono text-[11px] text-slate-300 focus:border-brand focus:outline-none"
                />
              </label>
            </template>
          </div>

          <div class="flex flex-wrap gap-2">
            <button
              type="button"
              data-testid="add-file-scope-btn"
              class="inline-flex items-center gap-1.5 rounded-lg border border-dashed border-slate-700 bg-canvas px-3 py-1.5 text-xs text-slate-300 hover:border-brand hover:text-white cursor-pointer"
              @click="addFileScope"
            >
              <Plus :size="13" />
              添加存档目录
            </button>
            <button
              type="button"
              data-testid="add-registry-scope-btn"
              class="inline-flex items-center gap-1.5 rounded-lg border border-dashed border-slate-700 bg-canvas px-3 py-1.5 text-xs text-slate-300 hover:border-warn hover:text-white cursor-pointer"
              @click="addRegistryScope"
            >
              <KeyRound :size="13" />
              添加 HKCU 注册表键
            </button>
          </div>
        </div>

        <div class="flex items-center justify-end gap-2 border-t border-slate-800 px-5 py-3.5 text-xs">
          <DialogClose
            class="rounded-lg border border-slate-700 px-3.5 py-1.5 text-slate-300 hover:bg-elevated cursor-pointer"
          >
            取消
          </DialogClose>
          <button
            type="button"
            :disabled="saving"
            data-testid="save-manual-rule-btn"
            class="inline-flex items-center gap-1.5 rounded-lg bg-brand px-4 py-1.5 font-semibold text-white hover:bg-blue-500 disabled:opacity-50 cursor-pointer"
            @click="handleSave"
          >
            <Save :size="13" />
            {{ saving ? "保存中..." : "保存并启用规则" }}
          </button>
        </div>
      </DialogContent>
    </DialogPortal>
  </DialogRoot>
</template>
