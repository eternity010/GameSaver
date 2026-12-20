<script setup lang="ts">
import { X } from "lucide-vue-next";
import { useToastStore } from "../../stores/toast";

const toast = useToastStore();

function toneClasses(tone: "info" | "success" | "warn" | "error") {
  switch (tone) {
    case "success":
      return "border-guard/40 bg-emerald-950/90 text-emerald-100";
    case "warn":
      return "border-warn/40 bg-amber-950/90 text-amber-100";
    case "error":
      return "border-danger/40 bg-rose-950/90 text-rose-100";
    default:
      return "border-slate-700 bg-elevated/95 text-slate-100";
  }
}
</script>

<template>
  <div class="pointer-events-none fixed bottom-10 right-4 z-50 flex flex-col gap-2">
    <div
      v-for="item in toast.items"
      :key="item.id"
      role="status"
      class="pointer-events-auto flex max-w-sm items-center justify-between gap-3 rounded-lg border px-3.5 py-2.5 text-xs shadow-xl backdrop-blur"
      :class="toneClasses(item.tone)"
    >
      <span>{{ item.message }}</span>
      <button
        type="button"
        class="opacity-70 hover:opacity-100 cursor-pointer"
        aria-label="关闭提示"
        @click="toast.dismiss(item.id)"
      >
        <X :size="14" />
      </button>
    </div>
  </div>
</template>
