<script setup lang="ts">
import {
  AlertTriangle,
  CheckCircle2,
  CloudUpload,
  FolderSync,
  Layers,
  Pencil,
  ShieldCheck,
  Sparkles,
  Tag,
} from "lucide-vue-next";
import type { BodyUpdateMode, BodyUpdatePreview } from "../../api/types";
import { formatBytes } from "../../utils/format";

defineProps<{
  preview: BodyUpdatePreview;
  confirmMismatch: boolean;
  applying: boolean;
  newDisplayName: string;
  canCloudUpload: boolean;
  autoUploadCloud: boolean;
  versionLabel: string;
  existingCloudCount: number;
}>();

const emit = defineEmits<{
  (e: "select-mode", mode: BodyUpdateMode): void;
  (e: "update:confirmMismatch", val: boolean): void;
  (e: "update:newDisplayName", val: string): void;
  (e: "update:autoUploadCloud", val: boolean): void;
  (e: "update:versionLabel", val: string): void;
}>();
</script>

<template>
  <div
    data-testid="update-body-preview"
    class="space-y-3 rounded-lg border border-slate-800 bg-canvas p-3.5 text-xs"
  >
    <!-- 更新模式切换 -->
    <div class="grid grid-cols-2 gap-2">
      <button
        type="button"
        data-testid="update-mode-full_replace"
        :class="[
          'flex flex-col items-start gap-1 rounded-lg border p-2.5 text-left transition cursor-pointer',
          preview.selectedMode === 'full_replace'
            ? 'border-brand bg-brand/10 text-white'
            : 'border-slate-800 bg-surface text-slate-400 hover:border-slate-700 hover:text-slate-200',
        ]"
        @click="emit('select-mode', 'full_replace')"
      >
        <div class="flex w-full items-center justify-between">
          <span class="inline-flex items-center gap-1.5 font-semibold">
            <FolderSync :size="13" class="text-brand" />
            完整新版替换
          </span>
          <span
            v-if="preview.recommendedMode === 'full_replace'"
            class="rounded-full bg-brand/20 px-1.5 py-0.5 text-[10px] font-medium text-blue-300"
          >
            推荐
          </span>
        </div>
        <span class="text-[11px] text-slate-400">原子替换整个游戏目录并自动回填受保护存档</span>
      </button>

      <button
        type="button"
        data-testid="update-mode-overlay_patch"
        :class="[
          'flex flex-col items-start gap-1 rounded-lg border p-2.5 text-left transition cursor-pointer',
          preview.selectedMode === 'overlay_patch'
            ? 'border-brand bg-brand/10 text-white'
            : 'border-slate-800 bg-surface text-slate-400 hover:border-slate-700 hover:text-slate-200',
        ]"
        @click="emit('select-mode', 'overlay_patch')"
      >
        <div class="flex w-full items-center justify-between">
          <span class="inline-flex items-center gap-1.5 font-semibold">
            <Layers :size="13" class="text-live" />
            增量补丁覆盖
          </span>
          <span
            v-if="preview.recommendedMode === 'overlay_patch'"
            class="rounded-full bg-live/20 px-1.5 py-0.5 text-[10px] font-medium text-emerald-300"
          >
            推荐
          </span>
        </div>
        <span class="text-[11px] text-slate-400">仅覆写补丁变动文件（支持失败自动回滚）</span>
      </button>
    </div>

    <!-- 路径与文件统计 -->
    <div class="space-y-1.5 rounded-md border border-slate-800/80 bg-surface/60 px-3 py-2 text-[11px]">
      <div class="flex flex-wrap items-center justify-between gap-2 text-slate-300">
        <span>
          待写入
          <strong class="text-white">{{ preview.sourceFileCount }}</strong>
          个文件（{{ formatBytes(preview.sourceTotalBytes) }}）
          <template v-if="preview.selectedMode === 'overlay_patch'">
            · 覆盖 <strong class="text-amber-300">{{ preview.overwriteFileCount }}</strong> / 新增
            <strong class="text-guard">{{ preview.addedFileCount }}</strong>
          </template>
        </span>
        <span class="inline-flex items-center gap-1 text-guard">
          <ShieldCheck :size="12" />
          源文件夹完整保留不动
        </span>
      </div>

      <div v-if="preview.unwrappedNestedDir" class="text-blue-300">
        已自动穿透外层单层套娃目录：{{ preview.resolvedSourceDir }}
      </div>

      <div class="flex flex-wrap items-center gap-x-3 gap-y-1 text-slate-400">
        <span>
          启动程序：
          <code class="font-mono text-slate-200">
            {{
              preview.selectedMode === "overlay_patch"
                ? preview.currentExecutableRel
                : preview.detectedExecutableRel || "未检测到 .exe"
            }}
          </code>
        </span>
        <span v-if="preview.skippedSaveFiles > 0" class="text-guard">
          · 已自动跳过源包内 {{ preview.skippedSaveFiles }} 个受保护存档文件（防覆盖进度）
        </span>
      </div>

      <div
        v-if="preview.newPortableSaveScopes.length"
        class="flex items-center gap-1 text-blue-300"
      >
        <Sparkles :size="12" />
        新版发现新增便携存档路径，更新后将自动增量合并：{{ preview.newPortableSaveScopes.join("、") }}
      </div>
    </div>

    <!-- 阻断原因 -->
    <div
      v-if="preview.blockingReason"
      data-testid="update-blocking-reason"
      class="flex items-start gap-2 rounded-lg border border-rose-500/40 bg-rose-500/10 px-3 py-2 text-rose-200"
    >
      <AlertTriangle :size="14" class="mt-0.5 shrink-0 text-rose-400" />
      <span>{{ preview.blockingReason }}</span>
    </div>

    <!-- 跨游戏 / 启动器变更二次确认 -->
    <div
      v-else-if="preview.identityWarning"
      data-testid="update-identity-warning"
      class="space-y-2 rounded-lg border border-amber-500/40 bg-amber-500/10 px-3 py-2.5 text-amber-200"
    >
      <div class="flex items-start gap-2">
        <AlertTriangle :size="14" class="mt-0.5 shrink-0 text-amber-400" />
        <span>{{ preview.identityWarning }}</span>
      </div>
      <label class="flex items-center gap-2 text-[11px] font-medium text-amber-100 cursor-pointer">
        <input
          type="checkbox"
          data-testid="update-confirm-mismatch-checkbox"
          :checked="confirmMismatch"
          class="rounded border-amber-500/60 bg-canvas"
          @change="emit('update:confirmMismatch', ($event.target as HTMLInputElement).checked)"
        />
        我已确认所选目录确为当前游戏的新版本，继续更新
      </label>
    </div>

    <!-- 补丁层级可能错位提示（覆盖 0 个旧文件） -->
    <div
      v-else-if="preview.patchAlignmentWarning"
      data-testid="update-patch-alignment-warning"
      class="flex items-start gap-2 rounded-lg border border-amber-500/40 bg-amber-500/10 px-3 py-2 text-amber-200"
    >
      <AlertTriangle :size="14" class="mt-0.5 shrink-0 text-amber-400" />
      <span>{{ preview.patchAlignmentWarning }}</span>
    </div>

    <div
      v-else
      class="flex items-center gap-1.5 text-[11px] text-guard"
    >
      <CheckCircle2 :size="13" />
      预检通过：更新前自动保护现有存档，原有自定义规则、封面与快照时间线均完整保留。
    </div>

    <!-- 顺手改名 + 云端版本标签联动 -->
    <div v-if="preview.canApply" class="space-y-3 border-t border-slate-800/80 pt-3">
      <div class="flex flex-wrap items-center gap-2">
        <span class="inline-flex items-center gap-1 text-slate-300">
          <Pencil :size="12" class="text-slate-400" />
          游戏显示名称
        </span>
        <input
          :value="newDisplayName"
          data-testid="update-new-display-name-input"
          type="text"
          :disabled="applying"
          placeholder="可顺手修改版本号，例如 ver1.1 → ver1.2"
          class="min-w-52 flex-1 rounded-md border border-slate-700 bg-surface px-2.5 py-1.5 text-xs text-white focus:border-brand focus:outline-none"
          @input="emit('update:newDisplayName', ($event.target as HTMLInputElement).value)"
        />
      </div>

      <div v-if="canCloudUpload" class="space-y-2 border-t border-slate-800/70 pt-2.5">
        <label class="flex items-center gap-2 text-slate-200 cursor-pointer">
          <input
            :checked="autoUploadCloud"
            data-testid="update-auto-upload-checkbox"
            type="checkbox"
            :disabled="applying"
            class="rounded border-slate-600 bg-surface"
            @change="emit('update:autoUploadCloud', ($event.target as HTMLInputElement).checked)"
          />
          <CloudUpload :size="13" class="text-live" />
          <span>更新完成后自动上传新版纯净本体到云端</span>
        </label>

        <div v-if="autoUploadCloud" class="space-y-1.5 pl-5">
          <div class="flex items-center gap-2">
            <span class="inline-flex items-center gap-1 text-[11px] text-slate-400">
              <Tag :size="11" />
              版本标签（可选）
            </span>
            <input
              :value="versionLabel"
              data-testid="update-version-label-input"
              type="text"
              maxlength="64"
              :disabled="applying"
              placeholder="如 v1.2、含汉化补丁"
              class="w-56 rounded-md border border-slate-700 bg-surface px-2.5 py-1 text-xs text-white placeholder:text-slate-500 focus:border-brand focus:outline-none"
              @input="emit('update:versionLabel', ($event.target as HTMLInputElement).value)"
            />
          </div>
          <p v-if="existingCloudCount > 0" class="text-[11px] text-slate-500">
            云端当前已有 {{ existingCloudCount }} 个历史本体版本，上传新版完成后可在「云端纯净本体」列表按需清理旧版释放网盘空间。
          </p>
        </div>
      </div>
    </div>
  </div>
</template>
