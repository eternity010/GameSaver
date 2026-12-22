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
  AlertTriangle,
  Check,
  Filter,
  FolderCheck,
  KeyRound,
  ShieldCheck,
  Trash2,
  X,
} from "lucide-vue-next";
import { computed, ref } from "vue";
import { useLibraryStore } from "../../stores/library";
import { useToastStore } from "../../stores/toast";
import { useVaultStore } from "../../stores/vault";
import { extractErrorMessage } from "../../utils/format";
import SuggestionScoreBreakdown, {
  type FileEvalView,
  type RegistryEvalView,
} from "./SuggestionScoreBreakdown.vue";

interface ProposedScopeView {
  kind: "file" | "registry";
  id?: string;
  root: string;
  policy?: string;
  include?: string[];
}

interface ProposalSummaryView {
  overall_confidence?: number;
  filtered_noise_count?: number;
  shared_root_downgrades?: string[];
  suggested_rule?: {
    scopes?: ProposedScopeView[];
  };
  file_evaluations?: FileEvalView[];
  registry_evaluations?: RegistryEvalView[];
}

const library = useLibraryStore();
const vault = useVaultStore();
const toast = useToastStore();

const applying = ref(false);
const activeSuggestion = computed(() => vault.pendingSuggestions[0] ?? null);

const parsedSummary = computed<ProposalSummaryView | null>(() => {
  if (!activeSuggestion.value?.summary_json) return null;
  try {
    return JSON.parse(activeSuggestion.value.summary_json) as ProposalSummaryView;
  } catch {
    return null;
  }
});

const proposedScopes = computed<ProposedScopeView[]>(() => {
  const fromRule = parsedSummary.value?.suggested_rule?.scopes;
  if (fromRule && fromRule.length > 0) return fromRule;
  const fallback: ProposedScopeView[] = [];
  const seen = new Set<string>();
  for (const ev of parsedSummary.value?.file_evaluations ?? []) {
    if (ev.verdict !== "confirmed_save") continue;
    const norm = ev.template_path.replace(/\\/g, "/");
    const slash = norm.lastIndexOf("/");
    const root = slash > 0 ? norm.slice(0, slash) : norm;
    if (!seen.has(root)) {
      seen.add(root);
      fallback.push({ kind: "file", root, policy: "whole_subtree" });
    }
  }
  return fallback;
});

function policyLabel(scope: ProposedScopeView): string {
  if (scope.kind === "registry") return "HKCU 注册表键";
  if (scope.policy === "explicit_files") return "仅指定文件（防误吞）";
  if (scope.policy === "include_globs") return "按规则匹配文件";
  return "整个子目录";
}

async function handleAccept() {
  if (!vault.game || !activeSuggestion.value) return;
  applying.value = true;
  try {
    await vault.acceptSuggestion(vault.game.game_id, activeSuggestion.value.suggestion_id);
    toast.push("已采纳 L3 建议规则并自动激活保护", "success");
    await library.loadGames();
  } catch (err) {
    toast.push(`采纳规则失败：${extractErrorMessage(err)}`, "error");
  } finally {
    applying.value = false;
  }
}

async function handleDismiss() {
  if (!vault.game || !activeSuggestion.value) return;
  try {
    await vault.dismissSuggestion(vault.game.game_id, activeSuggestion.value.suggestion_id);
    toast.flash("已忽略该条规则建议", "info");
    if (!vault.pendingSuggestions.length) {
      vault.suggestionSheetOpen = false;
    }
    await library.loadGames();
  } catch (err) {
    toast.push(`操作失败：${extractErrorMessage(err)}`, "error");
  }
}
</script>

<template>
  <DialogRoot v-model:open="vault.suggestionSheetOpen">
    <DialogPortal>
      <DialogOverlay class="fixed inset-0 z-40 bg-black/65 backdrop-blur-xs" />
      <DialogContent
        data-testid="rule-suggestion-sheet"
        class="fixed right-0 top-0 z-50 flex h-full w-full max-w-xl flex-col border-l border-slate-700/80 bg-surface shadow-2xl focus:outline-none"
      >
        <div class="flex items-center justify-between border-b border-slate-800 px-5 py-4">
          <div>
            <DialogTitle class="text-sm font-semibold text-white">
              L3 行为学习规则建议审阅
            </DialogTitle>
            <DialogDescription class="mt-0.5 text-xs text-slate-400">
              点击「采纳并立即保护」后，下方绿色清单中的存档范围将正式生效
            </DialogDescription>
          </div>
          <DialogClose
            class="rounded-md p-1 text-slate-400 hover:bg-elevated hover:text-white cursor-pointer"
            aria-label="关闭建议抽屉"
          >
            <X :size="17" />
          </DialogClose>
        </div>

        <div v-if="activeSuggestion" class="flex-1 space-y-4 overflow-y-auto p-5 text-xs">
          <div class="flex flex-wrap items-center gap-2">
            <span
              v-if="parsedSummary?.overall_confidence !== undefined"
              class="inline-flex items-center gap-1 rounded-full bg-guard/15 px-2.5 py-1 font-semibold text-guard"
            >
              <ShieldCheck :size="13" />
              综合置信度 {{ parsedSummary.overall_confidence }}%
            </span>
            <span
              v-if="proposedScopes.length"
              class="inline-flex items-center gap-1 rounded-full bg-brand/15 px-2.5 py-1 font-semibold text-blue-300"
            >
              <FolderCheck :size="12" />
              拟保护 {{ proposedScopes.length }} 个存档范围
            </span>
            <span
              v-if="parsedSummary?.filtered_noise_count !== undefined"
              data-testid="filtered-noise-badge"
              class="inline-flex items-center gap-1 rounded-full bg-elevated px-2.5 py-1 text-slate-300"
            >
              <Filter :size="12" />
              已自动过滤 {{ parsedSummary.filtered_noise_count }} 处日志 / Shader 缓存噪音
            </span>
          </div>

          <!-- 第一优先：清晰展示真正将被采纳保护的目录与注册表范围 -->
          <div
            v-if="proposedScopes.length"
            data-testid="proposed-scopes-section"
            class="space-y-2 rounded-xl border border-guard/35 bg-guard/10 p-3.5"
          >
            <h4 class="flex items-center gap-1.5 font-semibold text-emerald-200">
              <FolderCheck :size="14" class="text-guard" />
              将纳入保护的存档范围（采纳后生效）
            </h4>
            <div
              v-for="(scope, idx) in proposedScopes"
              :key="`${scope.kind}-${scope.root}-${idx}`"
              class="rounded-lg border border-guard/25 bg-canvas/85 p-2.5"
            >
              <div class="flex items-center justify-between gap-2">
                <span class="flex min-w-0 items-center gap-1.5 font-mono text-[11px] font-medium text-white">
                  <KeyRound v-if="scope.kind === 'registry'" :size="12" class="shrink-0 text-warn" />
                  <FolderCheck v-else :size="12" class="shrink-0 text-guard" />
                  <span class="break-all">{{ scope.root }}</span>
                </span>
                <span class="shrink-0 rounded bg-guard/20 px-1.5 py-0.5 text-[10px] font-medium text-emerald-300">
                  {{ policyLabel(scope) }}
                </span>
              </div>
              <div v-if="scope.include?.length" class="mt-1.5 flex flex-wrap gap-1">
                <span
                  v-for="item in scope.include"
                  :key="item"
                  class="rounded bg-elevated px-1.5 py-0.5 font-mono text-[10px] text-slate-300"
                >
                  {{ item }}
                </span>
              </div>
            </div>
            <p
              v-if="parsedSummary?.shared_root_downgrades?.length"
              class="flex items-start gap-1.5 text-[11px] text-amber-200"
            >
              <AlertTriangle :size="12" class="mt-0.5 shrink-0" />
              已触发共享目录保护：对公共根目录仅保留显式白名单文件，避免误吞其他文件。
            </p>
          </div>

          <SuggestionScoreBreakdown
            :suggestion-key="`${vault.suggestionSheetOpen}-${activeSuggestion.suggestion_id}`"
            :file-evaluations="parsedSummary?.file_evaluations ?? []"
            :registry-evaluations="parsedSummary?.registry_evaluations ?? []"
            :proposed-yaml="activeSuggestion.proposed_yaml"
          />
        </div>

        <div class="flex items-center justify-between border-t border-slate-800 px-5 py-3">
          <button
            type="button"
            data-testid="dismiss-suggestion-btn"
            class="flex items-center gap-1.5 rounded-lg border border-slate-700 px-3 py-1.5 text-xs text-slate-300 hover:bg-elevated cursor-pointer"
            @click="handleDismiss"
          >
            <Trash2 :size="13" />
            忽略此建议
          </button>
          <button
            type="button"
            :disabled="applying"
            data-testid="accept-suggestion-btn"
            class="flex items-center gap-1.5 rounded-lg bg-guard px-4 py-1.5 text-xs font-semibold text-slate-950 hover:bg-emerald-400 disabled:opacity-50 cursor-pointer"
            @click="handleAccept"
          >
            <Check :size="14" />
            采纳并立即保护
          </button>
        </div>
      </DialogContent>
    </DialogPortal>
  </DialogRoot>
</template>
