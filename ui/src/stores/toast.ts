import { defineStore } from "pinia";
import { ref } from "vue";
import { useNotificationsStore } from "./notifications";

export interface ToastItem {
  id: string;
  message: string;
  tone: "info" | "success" | "warn" | "error";
}

export interface ToastPushOptions {
  /** 是否同时归档进右上角通知中心历史并计入未读角标（默认 true） */
  archive?: boolean;
}

export const useToastStore = defineStore("toast", () => {
  const items = ref<ToastItem[]>([]);

  function push(
    message: string,
    tone: ToastItem["tone"] = "info",
    durationMs = 3600,
    options?: ToastPushOptions,
  ) {
    const id = `${Date.now()}-${Math.random()}`;
    items.value = [...items.value, { id, message, tone }].slice(-3);
    if (options?.archive !== false) {
      useNotificationsStore().recordNotification(message, tone);
    }
    if (durationMs > 0) {
      setTimeout(() => dismiss(id), durationMs);
    }
  }

  /** 仅展示短暂轻提示，不写入通知中心历史、不增加未读角标（适合开关、清理、忽略等常规交互确认） */
  function flash(message: string, tone: ToastItem["tone"] = "info", durationMs = 2800) {
    push(message, tone, durationMs, { archive: false });
  }

  function dismiss(id: string) {
    items.value = items.value.filter((t) => t.id !== id);
  }

  return { items, push, flash, dismiss };
});
