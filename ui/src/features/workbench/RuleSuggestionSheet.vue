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
import { Check, Filter, KeyRound, ShieldCheck, Trash2, X } from "lucide-vue-next";
import { computed, ref } from "vue";
import { useLibraryStore } from "../../stores/library";
import { useToastStore } from "../../stores/toast";
import { useVaultStore } from "../../stores/vault";
import { extractErrorMessage } from "../../utils/format";

interface ScoreFactorView {
  code: string;
  delta: number;
  reason: string;
}

interface ProposalSummaryView {
  overall_confidence?: number;
  filtered_noise_count?: number;
  shared_root_downgrades?: string[];
  file_evaluations?: Array<{
    template_path: string;
    score: number;
    verdict: string;
    factors: ScoreFactorView[];
  }>;
  registry_evaluations?: Array<{
    template_key_path: string;
    values: string[];
    score: number;
    verdict: string;
    factors: ScoreFactorView[];
  }>;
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
              基于 5 维纯确定性打分与共享根目录保护生成的存档路径清单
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
              v-if="parsedSummary?.filtered_noise_count !== undefined"
              data-testid="filtered-noise-badge"
              class="inline-flex items-center gap-1 rounded-full bg-elevated px-2.5 py-1 text-slate-300"
            >
              <Filter :size="12" />
              已自动过滤 {{ parsedSummary.filtered_noise_count }} 处日志 / Shader 缓存噪音
            </span>
          </div>

          <div
            v-if="parsedSummary?.file_evaluations?.length"
            class="space-y-2.5"
          >
            <h4 class="font-semibold text-slate-200">候选文件打分明细</h4>
            <div
              v-for="ev in parsedSummary.file_evaluations"
              :key="ev.template_path"
              class="rounded-lg border border-slate-800 bg-canvas p-3"
            >
              <div class="flex items-center justify-between gap-2">
                <span class="truncate font-mono text-[11px] text-white">{{ ev.template_path }}</span>
                <span class="shrink-0 rounded bg-brand/20 px-1.5 py-0.5 font-mono text-[11px] text-blue-300">
                  {{ ev.score }} 分 · {{ ev.verdict }}
                </span>
              </div>
              <div class="mt-2 flex flex-wrap gap-1.5">
                <span
                  v-for="f in ev.factors"
                  :key="`${ev.template_path}-${f.code}`"
                  :class="[
                    'rounded-full px-2 py-0.5 text-[10px]',
                    f.delta >= 0
                      ? 'bg-guard/15 text-emerald-300'
                      : 'bg-danger/15 text-rose-300',
                  ]"
                >
                  {{ f.delta >= 0 ? `+${f.delta}` : f.delta }} {{ f.reason }}
                </span>
              </div>
            </div>
          </div>

          <div
            v-if="parsedSummary?.registry_evaluations?.length"
            class="space-y-2.5"
          >
            <h4 class="flex items-center gap-1.5 font-semibold text-slate-200">
              <KeyRound :size="13" class="text-warn" />
              候选 HKCU 注册表键
            </h4>
            <div
              v-for="reg in parsedSummary.registry_evaluations"
              :key="reg.template_key_path"
              class="rounded-lg border border-slate-800 bg-canvas p-3"
            >
              <div class="font-mono text-[11px] text-amber-200">{{ reg.template_key_path }}</div>
              <div class="mt-1.5 flex flex-wrap gap-1.5">
                <span
                  v-for="f in reg.factors"
                  :key="`${reg.template_key_path}-${f.code}`"
                  class="rounded-full bg-warn/15 px-2 py-0.5 text-[10px] text-amber-200"
                >
                  {{ f.delta >= 0 ? `+${f.delta}` : f.delta }} {{ f.reason }}
                </span>
              </div>
            </div>
          </div>

          <div>
            <h4 class="mb-1.5 font-semibold text-slate-200">将写入的规则 YAML</h4>
            <pre
              class="max-h-56 overflow-auto rounded-lg border border-slate-800 bg-canvas p-3 font-mono text-[11px] text-slate-300"
            >{{ activeSuggestion.proposed_yaml }}</pre>
          </div>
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
