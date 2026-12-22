<script setup lang="ts">
import {
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogOverlay,
  AlertDialogPortal,
  AlertDialogRoot,
  AlertDialogTitle,
} from "reka-ui";

defineProps<{
  open: boolean;
  title: string;
}>();

const emit = defineEmits<{
  "update:open": [val: boolean];
  confirm: [];
}>();
</script>

<template>
  <AlertDialogRoot :open="open" @update:open="emit('update:open', $event)">
    <AlertDialogPortal>
      <AlertDialogOverlay class="fixed inset-0 z-40 bg-black/70 backdrop-blur-xs" />
      <AlertDialogContent
        data-testid="vault-confirm-dialog"
        class="fixed left-1/2 top-1/2 z-50 w-full max-w-md -translate-x-1/2 -translate-y-1/2 rounded-xl border border-slate-700 bg-surface p-5 shadow-2xl focus:outline-none"
      >
        <AlertDialogTitle class="text-sm font-semibold text-white">
          {{ title }}
        </AlertDialogTitle>
        <AlertDialogDescription class="mt-2 text-xs leading-relaxed text-slate-400">
          系统会先自动为当前工作区保存一份 <code class="text-slate-200">pre_restore</code> 保护快照，校验后原子替换；遇文件锁定将自动回滚。
        </AlertDialogDescription>
        <div class="mt-5 flex justify-end gap-2">
          <AlertDialogCancel
            class="rounded-lg border border-slate-700 px-3.5 py-1.5 text-xs text-slate-300 hover:bg-elevated cursor-pointer"
          >
            取消
          </AlertDialogCancel>
          <AlertDialogAction
            data-testid="vault-confirm-proceed-btn"
            class="rounded-lg bg-brand px-4 py-1.5 text-xs font-semibold text-white hover:bg-blue-500 cursor-pointer"
            @click="emit('confirm')"
          >
            确认执行
          </AlertDialogAction>
        </div>
      </AlertDialogContent>
    </AlertDialogPortal>
  </AlertDialogRoot>
</template>
