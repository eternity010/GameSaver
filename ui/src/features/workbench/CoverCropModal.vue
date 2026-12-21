<script setup lang="ts">
import { Check, Crop, RefreshCw, X } from "lucide-vue-next";
import { computed, onMounted, onUnmounted, ref, watch } from "vue";
import type { CapturedScreenFrame } from "../../api/types";

type AspectMode = "16:9" | "steam" | "free";
type DragKind = "move" | "draw" | "se" | "sw" | "ne" | "nw";

const props = defineProps<{
  frame: CapturedScreenFrame;
  saving?: boolean;
}>();

const emit = defineEmits<{
  confirm: [dataUrl: string];
  recapture: [];
  cancel: [];
}>();

const stageRef = ref<HTMLElement | null>(null);
const imgRef = ref<HTMLImageElement | null>(null);
const aspectMode = ref<AspectMode>("16:9");

// 归一化裁剪框坐标 (0..1)
const box = ref({ x: 0.15, y: 0.15, w: 0.7, h: 0.7 });

const ratioValue = computed<number | null>(() => {
  if (aspectMode.value === "16:9") return 16 / 9;
  if (aspectMode.value === "steam") return 460 / 215;
  return null;
});

const frameAspect = computed(() =>
  props.frame.height > 0 ? props.frame.width / props.frame.height : 16 / 9,
);

const pixelSize = computed(() => ({
  w: Math.max(1, Math.round(box.value.w * props.frame.width)),
  h: Math.max(1, Math.round(box.value.h * props.frame.height)),
}));

function resetBoxForAspect() {
  const target = ratioValue.value;
  if (!target) {
    box.value = { x: 0.15, y: 0.15, w: 0.7, h: 0.7 };
    return;
  }
  // 归一化比例换算：normH = normW * frameAspect / target
  let w = 0.68;
  let h = (w * frameAspect.value) / target;
  if (h > 0.78) {
    h = 0.78;
    w = (h * target) / frameAspect.value;
  }
  box.value = {
    x: (1 - w) / 2,
    y: (1 - h) / 2,
    w: Math.min(1, w),
    h: Math.min(1, h),
  };
}

watch([() => props.frame.dataUrl, aspectMode], resetBoxForAspect, { immediate: true });

let dragState: {
  kind: DragKind;
  startClientX: number;
  startClientY: number;
  originBox: { x: number; y: number; w: number; h: number };
  anchorX: number;
  anchorY: number;
} | null = null;

function clamp(v: number, min: number, max: number) {
  return Math.min(max, Math.max(min, v));
}

function getStagePoint(ev: PointerEvent) {
  const rect = stageRef.value?.getBoundingClientRect();
  if (!rect || rect.width <= 0 || rect.height <= 0) return { nx: 0, ny: 0, rect: null };
  return {
    nx: clamp((ev.clientX - rect.left) / rect.width, 0, 1),
    ny: clamp((ev.clientY - rect.top) / rect.height, 0, 1),
    rect,
  };
}

function startDrag(kind: DragKind, ev: PointerEvent) {
  ev.preventDefault();
  ev.stopPropagation();
  const pt = getStagePoint(ev);
  dragState = {
    kind,
    startClientX: ev.clientX,
    startClientY: ev.clientY,
    originBox: { ...box.value },
    anchorX: pt.nx,
    anchorY: pt.ny,
  };
  window.addEventListener("pointermove", onPointerMove);
  window.addEventListener("pointerup", onPointerUp);
}

function applyAspectRect(ax: number, ay: number, cx: number, cy: number) {
  const target = ratioValue.value;
  let dx = cx - ax;
  let dy = cy - ay;
  if (target) {
    const signX = dx >= 0 ? 1 : -1;
    const signY = dy >= 0 ? 1 : -1;
    let w = Math.abs(dx);
    let h = (w * frameAspect.value) / target;
    const maxW = signX > 0 ? 1 - ax : ax;
    const maxH = signY > 0 ? 1 - ay : ay;
    if (w > maxW) {
      w = maxW;
      h = (w * frameAspect.value) / target;
    }
    if (h > maxH) {
      h = maxH;
      w = (h * target) / frameAspect.value;
    }
    dx = signX * w;
    dy = signY * h;
  }
  const x = clamp(Math.min(ax, ax + dx), 0, 1);
  const y = clamp(Math.min(ay, ay + dy), 0, 1);
  const w = clamp(Math.abs(dx), 0.03, 1 - x);
  const h = clamp(Math.abs(dy), 0.03, 1 - y);
  box.value = { x, y, w, h };
}

function onPointerMove(ev: PointerEvent) {
  if (!dragState) return;
  const { nx, ny, rect } = getStagePoint(ev);
  if (!rect) return;
  const ob = dragState.originBox;

  if (dragState.kind === "move") {
    const dx = (ev.clientX - dragState.startClientX) / rect.width;
    const dy = (ev.clientY - dragState.startClientY) / rect.height;
    box.value = {
      ...ob,
      x: clamp(ob.x + dx, 0, 1 - ob.w),
      y: clamp(ob.y + dy, 0, 1 - ob.h),
    };
  } else if (dragState.kind === "draw") {
    applyAspectRect(dragState.anchorX, dragState.anchorY, nx, ny);
  } else if (dragState.kind === "se") {
    applyAspectRect(ob.x, ob.y, nx, ny);
  } else if (dragState.kind === "sw") {
    applyAspectRect(ob.x + ob.w, ob.y, nx, ny);
  } else if (dragState.kind === "ne") {
    applyAspectRect(ob.x, ob.y + ob.h, nx, ny);
  } else if (dragState.kind === "nw") {
    applyAspectRect(ob.x + ob.w, ob.y + ob.h, nx, ny);
  }
}

function onPointerUp() {
  dragState = null;
  window.removeEventListener("pointermove", onPointerMove);
  window.removeEventListener("pointerup", onPointerUp);
}

function exportCroppedDataUrl(): string {
  const img = imgRef.value;
  const sx = Math.round(box.value.x * props.frame.width);
  const sy = Math.round(box.value.y * props.frame.height);
  const sw = Math.max(1, Math.round(box.value.w * props.frame.width));
  const sh = Math.max(1, Math.round(box.value.h * props.frame.height));

  const maxOutW = 1280;
  const scale = sw > maxOutW ? maxOutW / sw : 1;
  const dw = Math.max(1, Math.round(sw * scale));
  const dh = Math.max(1, Math.round(sh * scale));

  try {
    const canvas = document.createElement("canvas");
    canvas.width = dw;
    canvas.height = dh;
    const ctx = canvas.getContext("2d");
    if (ctx && img && img.complete && img.naturalWidth > 0) {
      ctx.drawImage(img, sx, sy, sw, sh, 0, 0, dw, dh);
      const url = canvas.toDataURL("image/jpeg", 0.92);
      if (url.startsWith("data:image/")) return url;
    }
  } catch {
    // 浏览器测试环境（无真实 Canvas 实现）降级回传原截图帧
  }
  return props.frame.dataUrl;
}

function handleConfirm() {
  if (props.saving) return;
  emit("confirm", exportCroppedDataUrl());
}

function onKeyDown(ev: KeyboardEvent) {
  if (ev.key === "Escape") {
    ev.preventDefault();
    ev.stopPropagation();
    ev.stopImmediatePropagation();
    emit("cancel");
  } else if (ev.key === "Enter") {
    ev.preventDefault();
    ev.stopPropagation();
    handleConfirm();
  }
}

onMounted(() => window.addEventListener("keydown", onKeyDown, true));
onUnmounted(() => {
  window.removeEventListener("keydown", onKeyDown, true);
  onPointerUp();
});
</script>

<template>
  <div
    data-testid="cover-crop-modal"
    class="pointer-events-auto fixed inset-0 z-[70] flex flex-col bg-slate-950/95 backdrop-blur-xs select-none"
  >
    <!-- 顶部裁剪控制条 -->
    <div class="flex flex-wrap items-center justify-between gap-3 border-b border-slate-800 bg-surface px-5 py-3 text-xs">
      <div class="flex items-center gap-3">
        <span class="flex items-center gap-1.5 font-semibold text-white">
          <Crop :size="15" class="text-brand" />
          内置封面裁剪器
        </span>
        <div class="flex items-center gap-1 rounded-lg bg-canvas p-1">
          <button
            v-for="opt in [
              { id: '16:9', label: '16:9 封面' },
              { id: 'steam', label: '460×215 Steam' },
              { id: 'free', label: '自由框选' },
            ] as const"
            :key="opt.id"
            type="button"
            :class="[
              'rounded-md px-2.5 py-1 text-[11px] font-medium cursor-pointer',
              aspectMode === opt.id
                ? 'bg-brand text-white'
                : 'text-slate-400 hover:text-white',
            ]"
            @click="aspectMode = opt.id"
          >
            {{ opt.label }}
          </button>
        </div>
        <span class="font-mono text-[11px] text-slate-400">
          选区 {{ pixelSize.w }} × {{ pixelSize.h }} px · 拖动选区移动或在空白处重画
        </span>
      </div>

      <div class="flex items-center gap-2">
        <button
          type="button"
          :disabled="saving"
          class="inline-flex items-center gap-1 rounded-lg border border-slate-700 bg-elevated px-3 py-1.5 text-slate-200 hover:bg-slate-700 cursor-pointer"
          @click="emit('recapture')"
        >
          <RefreshCw :size="13" />
          重新截屏
        </button>
        <button
          type="button"
          class="inline-flex items-center gap-1 rounded-lg border border-slate-700 px-3 py-1.5 text-slate-300 hover:bg-elevated cursor-pointer"
          @click="emit('cancel')"
        >
          <X :size="13" />
          取消
        </button>
        <button
          type="button"
          data-testid="confirm-crop-btn"
          :disabled="saving"
          class="inline-flex items-center gap-1.5 rounded-lg bg-guard px-4 py-1.5 font-semibold text-slate-950 hover:bg-emerald-400 disabled:opacity-50 cursor-pointer"
          @click="handleConfirm"
        >
          <Check :size="14" />
          {{ saving ? "正在保存封面..." : "确认裁剪并设为封面" }}
        </button>
      </div>
    </div>

    <!-- 截屏画布与暗角裁剪框 -->
    <div class="flex flex-1 items-center justify-center overflow-hidden p-5">
      <div
        ref="stageRef"
        class="relative inline-block max-h-full max-w-full cursor-crosshair overflow-hidden rounded-lg border border-slate-700 shadow-2xl"
        @pointerdown="startDrag('draw', $event)"
      >
        <img
          ref="imgRef"
          :src="frame.dataUrl"
          alt="截屏画面"
          class="block max-h-[calc(100vh-110px)] max-w-[calc(100vw-48px)] object-contain"
          draggable="false"
        />

        <!-- 选区高亮框（利用巨大 box-shadow 形成四周压暗遮罩） -->
        <div
          class="absolute cursor-move border-2 border-brand shadow-[0_0_0_9999px_rgba(2,6,23,0.68)]"
          :style="{
            left: `${box.x * 100}%`,
            top: `${box.y * 100}%`,
            width: `${box.w * 100}%`,
            height: `${box.h * 100}%`,
          }"
          @pointerdown="startDrag('move', $event)"
        >
          <span
            v-for="corner in [
              { k: 'nw', cls: '-left-1.5 -top-1.5 cursor-nwse-resize' },
              { k: 'ne', cls: '-right-1.5 -top-1.5 cursor-nesw-resize' },
              { k: 'sw', cls: '-bottom-1.5 -left-1.5 cursor-nesw-resize' },
              { k: 'se', cls: '-bottom-1.5 -right-1.5 cursor-nwse-resize' },
            ] as const"
            :key="corner.k"
            :class="[
              'absolute h-3 w-3 rounded-xs border border-white bg-brand shadow',
              corner.cls,
            ]"
            @pointerdown="startDrag(corner.k, $event)"
          />
        </div>
      </div>
    </div>
  </div>
</template>
