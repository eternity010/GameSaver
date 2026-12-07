import { ref } from "vue";

export type ToastKind = "success" | "info" | "warning" | "error";

export interface ToastItem {
  id: number;
  kind: ToastKind;
  message: string;
  actionLabel?: string;
  onAction?: () => void;
}

export interface ShowToastOptions {
  kind?: ToastKind;
  durationMs?: number;
  actionLabel?: string;
  onAction?: () => void;
}

const MAX_TOASTS = 3;
const toasts = ref<ToastItem[]>([]);
const timers = new Map<number, ReturnType<typeof setTimeout>>();
let nextToastId = 1;

export function dismissToast(id: number): void {
  const timer = timers.get(id);
  if (timer) {
    clearTimeout(timer);
    timers.delete(id);
  }
  const index = toasts.value.findIndex((item) => item.id === id);
  if (index !== -1) {
    toasts.value.splice(index, 1);
  }
}

export function showToast(message: string, options: ShowToastOptions = {}): number {
  const text = message.trim();
  if (!text) return 0;
  const kind: ToastKind = options.kind ?? "info";
  const durationMs = options.durationMs ?? (kind === "error" ? 4800 : 3200);
  const id = nextToastId++;
  const entry: ToastItem = {
    id,
    kind,
    message: text,
    actionLabel: options.actionLabel,
    onAction: options.onAction,
  };
  toasts.value.push(entry);
  while (toasts.value.length > MAX_TOASTS) {
    const oldest = toasts.value[0];
    if (!oldest) break;
    dismissToast(oldest.id);
  }
  if (durationMs > 0) {
    timers.set(id, setTimeout(() => dismissToast(id), durationMs));
  }
  return id;
}

export function useToasts() {
  return {
    toasts,
    showToast,
    dismissToast,
  };
}

/** 仅用于测试清空全局提示队列与定时器。 */
export function resetToastsForTest(): void {
  for (const timer of timers.values()) {
    clearTimeout(timer);
  }
  timers.clear();
  toasts.value = [];
  nextToastId = 1;
}
