<script setup lang="ts">
import { Gamepad2 } from "lucide-vue-next";
import { computed } from "vue";
import type { CoverAssetView } from "../api/types";
import { useLibraryStore } from "../stores/library";

const props = withDefaults(
  defineProps<{
    gameId: string;
    displayName: string;
    size?: "rail" | "card" | "hero";
    coverOverride?: CoverAssetView | null;
  }>(),
  { size: "card", coverOverride: undefined },
);

const library = useLibraryStore();

const cover = computed(() =>
  props.coverOverride !== undefined
    ? props.coverOverride
    : (library.coversByGameId[props.gameId] ?? null),
);

const GRADIENT_PALETTES = [
  "from-indigo-900 via-slate-900 to-cyan-950",
  "from-violet-900 via-slate-900 to-fuchsia-950",
  "from-emerald-900 via-slate-900 to-teal-950",
  "from-sky-900 via-slate-900 to-blue-950",
  "from-amber-900 via-slate-900 to-orange-950",
  "from-rose-900 via-slate-900 to-pink-950",
];

const gradientClass = computed(() => {
  let hash = 0;
  for (let i = 0; i < props.gameId.length; i += 1) {
    hash = (hash * 31 + props.gameId.charCodeAt(i)) >>> 0;
  }
  return GRADIENT_PALETTES[hash % GRADIENT_PALETTES.length];
});

const monogram = computed(() => {
  const clean = props.displayName.trim();
  if (!clean) return "G";
  return clean.slice(0, 2).toUpperCase();
});
</script>

<template>
  <div class="relative h-full w-full overflow-hidden bg-slate-900 select-none">
    <img
      v-if="cover?.dataUrl"
      :src="cover.dataUrl"
      :alt="displayName"
      :data-testid="`game-cover-img-${gameId}`"
      class="h-full w-full object-cover"
      draggable="false"
    />
    <div
      v-else
      :class="['flex h-full w-full items-center justify-center bg-gradient-to-br', gradientClass]"
    >
      <span
        v-if="size === 'rail'"
        class="text-[10px] font-bold tracking-tight text-white/80"
      >
        {{ monogram }}
      </span>
      <div v-else class="flex flex-col items-center gap-1.5 text-white/75">
        <Gamepad2 :size="size === 'hero' ? 22 : 26" class="opacity-70" />
        <span class="max-w-[80%] truncate text-xs font-semibold tracking-wide">
          {{ displayName }}
        </span>
      </div>
    </div>
  </div>
</template>
