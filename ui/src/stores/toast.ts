import { defineStore } from "pinia";
import { ref } from "vue";
import { useNotificationsStore } from "./notifications";

export interface ToastItem {
  id: string;
  message: string;
  tone: "info" | "success" | "warn" | "error";
}

export const useToastStore = defineStore("toast", () => {
  const items = ref<ToastItem[]>([]);

  function push(message: string, tone: ToastItem["tone"] = "info", durationMs = 3600) {
    const id = `${Date.now()}-${Math.random()}`;
    items.value = [...items.value, { id, message, tone }].slice(-3);
    useNotificationsStore().recordNotification(message, tone);
    if (durationMs > 0) {
      setTimeout(() => dismiss(id), durationMs);
    }
  }

  function dismiss(id: string) {
    items.value = items.value.filter((t) => t.id !== id);
  }

  return { items, push, dismiss };
});
