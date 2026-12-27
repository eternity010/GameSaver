<script setup lang="ts">
import {
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuPortal,
  DropdownMenuRoot,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "reka-ui";
import {
  CloudUpload,
  FileCode2,
  FolderOpen,
  FolderSync,
  ImagePlus,
  Settings2,
  ShieldAlert,
} from "lucide-vue-next";

defineProps<{
  gameId: string;
  canOpenDir?: boolean;
  canUpdateBody?: boolean;
}>();

const emit = defineEmits<{
  (e: "edit-cover"): void;
  (e: "quick-sync"): void;
  (e: "export-ludusavi"): void;
  (e: "open-install-dir"): void;
  (e: "update-body"): void;
  (e: "open-env-tab"): void;
}>();
</script>

<template>
  <DropdownMenuRoot>
    <DropdownMenuTrigger as-child>
      <button
        type="button"
        data-testid="hero-gear-btn"
        aria-label="更多操作"
        class="flex h-9 w-9 items-center justify-center rounded-lg border border-slate-700 bg-elevated text-slate-300 hover:bg-slate-700 hover:text-white cursor-pointer"
      >
        <Settings2 :size="15" />
      </button>
    </DropdownMenuTrigger>
    <DropdownMenuPortal>
      <DropdownMenuContent
        align="end"
        :side-offset="6"
        data-testid="hero-gear-menu"
        class="z-50 min-w-48 rounded-lg border border-slate-700 bg-elevated p-1.5 text-xs text-slate-200 shadow-2xl"
      >
        <DropdownMenuItem
          class="flex cursor-pointer items-center gap-2 rounded-md px-2.5 py-2 outline-none hover:bg-slate-700/80"
          @select="emit('edit-cover')"
        >
          <ImagePlus :size="14" class="text-amber-300" />
          设置 / 更换游戏封面
        </DropdownMenuItem>
        <DropdownMenuItem
          class="flex cursor-pointer items-center gap-2 rounded-md px-2.5 py-2 outline-none hover:bg-slate-700/80"
          @select="emit('quick-sync')"
        >
          <CloudUpload :size="14" class="text-live" />
          同步当前分支到云端
        </DropdownMenuItem>
        <DropdownMenuItem
          class="flex cursor-pointer items-center gap-2 rounded-md px-2.5 py-2 outline-none hover:bg-slate-700/80"
          @select="emit('export-ludusavi')"
        >
          <FileCode2 :size="14" class="text-blue-400" />
          导出 Ludusavi YAML 规则
        </DropdownMenuItem>
        <DropdownMenuSeparator class="my-1 h-px bg-slate-700/80" />
        <DropdownMenuItem
          v-if="canOpenDir"
          data-testid="gear-open-install-dir-item"
          class="flex cursor-pointer items-center gap-2 rounded-md px-2.5 py-2 outline-none hover:bg-slate-700/80"
          @select="emit('open-install-dir')"
        >
          <FolderOpen :size="14" class="text-slate-300" />
          打开游戏目录（浏览本地文件）
        </DropdownMenuItem>
        <DropdownMenuItem
          v-if="canUpdateBody"
          data-testid="gear-update-body-item"
          class="flex cursor-pointer items-center gap-2 rounded-md px-2.5 py-2 outline-none hover:bg-slate-700/80"
          @select="emit('update-body')"
        >
          <FolderSync :size="14" class="text-brand" />
          更新本地本体 / 打补丁
        </DropdownMenuItem>
        <DropdownMenuItem
          class="flex cursor-pointer items-center gap-2 rounded-md px-2.5 py-2 outline-none hover:bg-slate-700/80"
          @select="emit('open-env-tab')"
        >
          <ShieldAlert :size="14" class="text-warn" />
          管理本体版本 / 重绑目录
        </DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenuPortal>
  </DropdownMenuRoot>
</template>
