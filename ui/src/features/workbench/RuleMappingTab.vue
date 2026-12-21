<script setup lang="ts">
import {
  DialogClose,
  DialogContent,
  DialogOverlay,
  DialogPortal,
  DialogRoot,
  DialogTitle,
} from "reka-ui";
import { FileCode2, FolderOpen, KeyRound, Pencil, Save, Sparkles, X } from "lucide-vue-next";
import { ref, watch } from "vue";
import { useToastStore } from "../../stores/toast";
import { useVaultStore } from "../../stores/vault";
import { extractErrorMessage } from "../../utils/format";

const vault = useVaultStore();
const toast = useToastStore();

const steamIdDraft = ref("");
const savingSteamId = ref(false);
const exportModalOpen = ref(false);
const exportedYaml = ref("");

watch(
  () => vault.game?.steam_id_override,
  (val) => {
    steamIdDraft.value = val ?? "";
  },
  { immediate: true },
);

async function saveSteamId() {
  if (!vault.game) return;
  savingSteamId.value = true;
  try {
    const trimmed = steamIdDraft.value.trim();
    await vault.setSteamIdOverride(vault.game.game_id, trimmed || null);
    toast.push("已更新跨机 SteamID 映射覆盖", "success");
  } catch (err) {
    toast.push(`保存失败：${extractErrorMessage(err)}`, "error");
  } finally {
    savingSteamId.value = false;
  }
}

async function openExportYaml() {
  if (!vault.game) return;
  try {
    exportedYaml.value = await vault.exportLudusavi(vault.game.game_id);
    exportModalOpen.value = true;
  } catch (err) {
    toast.push(`导出失败：${extractErrorMessage(err)}`, "error");
  }
}

defineExpose({ openExportYaml });
</script>

<template>
  <div v-if="vault.game" class="space-y-4">
    <!-- 规则概览 -->
    <div class="rounded-xl border border-slate-800 bg-surface p-5">
      <div class="flex flex-wrap items-center justify-between gap-3">
        <div>
          <h3 class="text-sm font-semibold text-white">当前生效存档规则 (SaveRuleDocument)</h3>
          <p class="mt-0.5 text-xs text-slate-400">
            统一采用可移植路径变量（&lt;winAppData&gt; / &lt;steamUserData&gt;/&lt;steamId&gt;），确保跨设备零路径漂移。
          </p>
        </div>
        <div class="flex items-center gap-2">
          <button
            type="button"
            data-testid="open-rule-editor-btn"
            class="flex items-center gap-1.5 rounded-lg bg-brand px-3 py-1.5 text-xs font-semibold text-white hover:bg-blue-500 cursor-pointer"
            @click="vault.ruleEditorOpen = true"
          >
            <Pencil :size="13" />
            {{ vault.activeRule ? "编辑 / 添加目录" : "手动指定存档目录" }}
          </button>
          <button
            v-if="vault.activeRule"
            type="button"
            class="flex items-center gap-1.5 rounded-lg border border-slate-700 bg-elevated px-3 py-1.5 text-xs text-slate-200 hover:bg-slate-700 cursor-pointer"
            @click="openExportYaml"
          >
            <FileCode2 :size="13" class="text-blue-400" />
            导出 Ludusavi YAML
          </button>
        </div>
      </div>

      <div v-if="vault.activeRule" class="mt-4 space-y-2.5">
        <div class="flex items-center gap-2 text-xs text-slate-400">
          <span class="rounded bg-guard/15 px-2 py-0.5 text-[11px] font-medium text-guard">
            来源：{{ vault.activeRule.source }}
          </span>
          <span class="rounded bg-elevated px-2 py-0.5 text-[11px] text-slate-300">
            置信度 {{ vault.activeRule.confidence }}%
          </span>
          <span class="rounded bg-elevated px-2 py-0.5 text-[11px] text-slate-300">
            共 {{ vault.activeRule.scopes.length }} 条受保护作用域
          </span>
        </div>

        <div
          v-for="scope in vault.activeRule.scopes"
          :key="scope.id"
          class="rounded-lg border border-slate-800 bg-canvas p-3 text-xs"
        >
          <div class="flex items-center justify-between gap-2">
            <span class="flex items-center gap-1.5 font-mono text-white">
              <FolderOpen v-if="scope.kind === 'file'" :size="13" class="text-brand" />
              <KeyRound v-else :size="13" class="text-warn" />
              {{ scope.root }}
            </span>
            <span class="rounded bg-elevated px-2 py-0.5 text-[10px] text-slate-400">
              {{ scope.kind === "file" ? scope.policy : "HKCU 注册表" }}
            </span>
          </div>
          <div
            v-if="scope.kind === 'file' && scope.include?.length"
            class="mt-1.5 font-mono text-[11px] text-emerald-300"
          >
            include: {{ scope.include.join(", ") }}
          </div>
          <div
            v-if="scope.kind === 'file' && scope.exclude?.length"
            class="mt-1 font-mono text-[11px] text-slate-500"
          >
            exclude: {{ scope.exclude.join(", ") }}
          </div>
        </div>
      </div>

      <div
        v-else
        class="mt-4 flex flex-wrap items-center justify-between gap-3 rounded-lg border border-dashed border-slate-700 bg-canvas p-4 text-xs text-slate-400"
      >
        <div class="flex items-center gap-3">
          <Sparkles :size="16" class="shrink-0 text-live" />
          <span>
            当前游戏尚未绑定静态规则。直接启动游戏游玩并存盘一次，L2 实时 ETW 与 L3 打分器将在退出时自动推荐路径；也可以直接点击右侧手动指定目录。
          </span>
        </div>
        <button
          type="button"
          class="rounded-lg border border-slate-700 bg-elevated px-3 py-1.5 text-xs font-medium text-white hover:bg-slate-700 cursor-pointer"
          @click="vault.ruleEditorOpen = true"
        >
          立即手动配置
        </button>
      </div>
    </div>

    <!-- SteamID 跨机映射覆盖 -->
    <div class="rounded-xl border border-slate-800 bg-surface p-5">
      <h4 class="text-xs font-semibold text-white">跨账号 / 跨机器 &lt;steamId&gt; 显式覆盖</h4>
      <p class="mt-1 text-xs text-slate-400">
        留空时自动解析本机 Steam 活跃账号 ID；若需手动映射至特定 Steam3/Steam64 目录，可在此覆盖。
      </p>
      <div class="mt-3 flex gap-2">
        <input
          v-model="steamIdDraft"
          type="text"
          placeholder="留空自动解析，或填写 Steam3 / Steam64 ID"
          class="w-72 rounded-lg border border-slate-700 bg-canvas px-3 py-1.5 font-mono text-xs text-white focus:border-brand focus:outline-none"
        />
        <button
          type="button"
          :disabled="savingSteamId"
          class="flex items-center gap-1.5 rounded-lg bg-brand px-3.5 py-1.5 text-xs font-semibold text-white hover:bg-blue-500 disabled:opacity-50 cursor-pointer"
          @click="saveSteamId"
        >
          <Save :size="13" />
          保存映射
        </button>
      </div>
    </div>

    <!-- Ludusavi YAML 导出弹窗 -->
    <DialogRoot v-model:open="exportModalOpen">
      <DialogPortal>
        <DialogOverlay class="fixed inset-0 z-40 bg-black/70 backdrop-blur-xs" />
        <DialogContent
          class="fixed left-1/2 top-1/2 z-50 w-full max-w-2xl -translate-x-1/2 -translate-y-1/2 rounded-xl border border-slate-700 bg-surface p-5 shadow-2xl focus:outline-none"
        >
          <div class="flex items-center justify-between border-b border-slate-800 pb-3">
            <DialogTitle class="text-sm font-semibold text-white">
              导出 Ludusavi 兼容 YAML 规则
            </DialogTitle>
            <DialogClose
              class="rounded p-1 text-slate-400 hover:bg-elevated hover:text-white cursor-pointer"
            >
              <X :size="16" />
            </DialogClose>
          </div>
          <pre
            class="mt-4 max-h-80 overflow-auto rounded-lg border border-slate-800 bg-canvas p-3 font-mono text-xs text-emerald-300"
          >{{ exportedYaml }}</pre>
        </DialogContent>
      </DialogPortal>
    </DialogRoot>
  </div>
</template>
