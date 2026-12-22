<script setup lang="ts">
import { ChevronDown, ChevronRight, KeyRound } from "lucide-vue-next";
import { computed, ref, watch } from "vue";

export interface ScoreFactorView {
  code: string;
  delta: number;
  reason: string;
}

export interface FileEvalView {
  template_path: string;
  score: number;
  verdict: string;
  factors: ScoreFactorView[];
}

export interface RegistryEvalView {
  template_key_path: string;
  values: string[];
  score: number;
  verdict: string;
  factors: ScoreFactorView[];
}

const props = defineProps<{
  suggestionKey?: string;
  fileEvaluations: FileEvalView[];
  registryEvaluations: RegistryEvalView[];
  proposedYaml: string;
}>();

const showNoiseDetails = ref(false);
const showRawYaml = ref(false);

watch(
  () => props.suggestionKey,
  () => {
    showNoiseDetails.value = false;
    showRawYaml.value = false;
  },
);

const matchedFiles = computed(() =>
  [...props.fileEvaluations]
    .filter((ev) => ev.verdict !== "noise")
    .sort((a, b) => b.score - a.score),
);

const noiseFiles = computed(() =>
  [...props.fileEvaluations]
    .filter((ev) => ev.verdict === "noise")
    .sort((a, b) => b.score - a.score),
);

const matchedRegs = computed(() =>
  [...props.registryEvaluations]
    .filter((ev) => ev.verdict !== "noise")
    .sort((a, b) => b.score - a.score),
);

const noiseRegs = computed(() =>
  [...props.registryEvaluations]
    .filter((ev) => ev.verdict === "noise")
    .sort((a, b) => b.score - a.score),
);

const totalNoiseItems = computed(() => noiseFiles.value.length + noiseRegs.value.length);

function verdictLabel(verdict: string): string {
  if (verdict === "confirmed_save") return "确认存档";
  if (verdict === "suspected") return "疑似候选";
  if (verdict === "config_only") return "仅配置";
  return "已过滤噪音";
}
</script>

<template>
  <div class="space-y-4">
    <!-- 正命中 / 疑似的存档打分依据（高分优先，不再被噪音淹没） -->
    <div
      v-if="matchedFiles.length"
      data-testid="matched-candidates-section"
      class="space-y-2.5"
    >
      <h4 class="font-semibold text-slate-200">命中的存档打分依据（{{ matchedFiles.length }}）</h4>
      <div
        v-for="ev in matchedFiles"
        :key="ev.template_path"
        class="rounded-lg border border-slate-800 bg-canvas p-3"
      >
        <div class="flex items-center justify-between gap-2">
          <span class="break-all font-mono text-[11px] text-white">{{ ev.template_path }}</span>
          <span
            :class="[
              'shrink-0 rounded px-1.5 py-0.5 font-mono text-[11px]',
              ev.verdict === 'confirmed_save'
                ? 'bg-guard/20 text-emerald-300'
                : 'bg-warn/20 text-amber-200',
            ]"
          >
            {{ ev.score }} 分 · {{ verdictLabel(ev.verdict) }}
          </span>
        </div>
        <div class="mt-2 flex flex-wrap gap-1.5">
          <span
            v-for="f in ev.factors"
            :key="`${ev.template_path}-${f.code}`"
            :class="[
              'rounded-full px-2 py-0.5 text-[10px]',
              f.delta >= 0 ? 'bg-guard/15 text-emerald-300' : 'bg-danger/15 text-rose-300',
            ]"
          >
            {{ f.delta >= 0 ? `+${f.delta}` : f.delta }} {{ f.reason }}
          </span>
        </div>
      </div>
    </div>

    <div v-if="matchedRegs.length" class="space-y-2.5">
      <h4 class="flex items-center gap-1.5 font-semibold text-slate-200">
        <KeyRound :size="13" class="text-warn" />
        命中的 HKCU 注册表键（{{ matchedRegs.length }}）
      </h4>
      <div
        v-for="reg in matchedRegs"
        :key="reg.template_key_path"
        class="rounded-lg border border-slate-800 bg-canvas p-3"
      >
        <div class="flex items-center justify-between gap-2">
          <span class="break-all font-mono text-[11px] text-amber-200">{{ reg.template_key_path }}</span>
          <span class="shrink-0 rounded bg-warn/20 px-1.5 py-0.5 font-mono text-[11px] text-amber-200">
            {{ reg.score }} 分 · {{ verdictLabel(reg.verdict) }}
          </span>
        </div>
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

    <!-- 默认折叠：已自动过滤掉的噪音明细（不纳入保护，按需展开审计） -->
    <div v-if="totalNoiseItems > 0" class="rounded-lg border border-slate-800 bg-canvas/50">
      <button
        type="button"
        data-testid="toggle-noise-details"
        class="flex w-full items-center justify-between px-3 py-2 text-[11px] text-slate-400 hover:text-slate-200 cursor-pointer"
        @click="showNoiseDetails = !showNoiseDetails"
      >
        <span class="flex items-center gap-1.5">
          <ChevronDown v-if="showNoiseDetails" :size="13" />
          <ChevronRight v-else :size="13" />
          已自动排除的噪音明细（{{ totalNoiseItems }} 项，不会被采纳）
        </span>
        <span class="text-[10px] text-slate-500">{{ showNoiseDetails ? "收起" : "展开" }}</span>
      </button>
      <div
        v-if="showNoiseDetails"
        data-testid="noise-details-list"
        class="space-y-2 border-t border-slate-800 p-3"
      >
        <div
          v-for="ev in noiseFiles"
          :key="ev.template_path"
          class="rounded border border-slate-800/80 bg-canvas p-2.5"
        >
          <div class="flex items-center justify-between gap-2">
            <span class="truncate font-mono text-[10px] text-slate-400">{{ ev.template_path }}</span>
            <span class="shrink-0 font-mono text-[10px] text-slate-500">{{ ev.score }} 分</span>
          </div>
          <div class="mt-1 flex flex-wrap gap-1">
            <span
              v-for="f in ev.factors"
              :key="`${ev.template_path}-${f.code}`"
              class="rounded-full bg-danger/10 px-2 py-0.5 text-[10px] text-rose-300/90"
            >
              {{ f.delta >= 0 ? `+${f.delta}` : f.delta }} {{ f.reason }}
            </span>
          </div>
        </div>
        <div
          v-for="reg in noiseRegs"
          :key="reg.template_key_path"
          class="rounded border border-slate-800/80 bg-canvas p-2.5"
        >
          <div class="flex items-center justify-between gap-2">
            <span class="truncate font-mono text-[10px] text-slate-400">{{ reg.template_key_path }}</span>
            <span class="shrink-0 font-mono text-[10px] text-slate-500">{{ reg.score }} 分</span>
          </div>
        </div>
      </div>
    </div>

    <!-- 默认折叠：原始 YAML（高级查看） -->
    <div class="rounded-lg border border-slate-800 bg-canvas/50">
      <button
        type="button"
        data-testid="toggle-raw-yaml"
        class="flex w-full items-center justify-between px-3 py-2 text-[11px] text-slate-400 hover:text-slate-200 cursor-pointer"
        @click="showRawYaml = !showRawYaml"
      >
        <span class="flex items-center gap-1.5">
          <ChevronDown v-if="showRawYaml" :size="13" />
          <ChevronRight v-else :size="13" />
          查看完整规则 YAML（高级）
        </span>
        <span class="text-[10px] text-slate-500">{{ showRawYaml ? "收起" : "展开" }}</span>
      </button>
      <pre
        v-if="showRawYaml"
        class="max-h-56 overflow-auto border-t border-slate-800 bg-canvas p-3 font-mono text-[11px] text-slate-300"
      >{{ proposedYaml }}</pre>
    </div>
  </div>
</template>
