<script setup lang="ts">
import { SwitchRoot, SwitchThumb } from "reka-ui";
import { CloudDownload, CloudUpload, Sparkles } from "lucide-vue-next";
import { ref, watch } from "vue";
import { useSettingsStore } from "../../stores/settings";
import { useToastStore } from "../../stores/toast";
import { extractErrorMessage } from "../../utils/format";

const settingsStore = useSettingsStore();
const toast = useToastStore();

const cooldownSecInput = ref("60");
const keepVersionsInput = ref("20");
const keepAutosavesInput = ref("2");
const deviceNameInput = ref("");

watch(
  () => settingsStore.settings,
  (s) => {
    cooldownSecInput.value = String(s.hotSnapshotCooldownSec);
    keepVersionsInput.value = String(s.retentionPolicy.keep_versions_per_branch);
    keepAutosavesInput.value = String(s.retentionPolicy.keep_autosaves_per_game);
    deviceNameInput.value = s.deviceName;
  },
  { immediate: true, deep: true },
);

function parseBoundedInt(raw: string, fallback: number, min: number, max: number): number {
  const n = Number.parseInt(String(raw).trim(), 10);
  if (!Number.isFinite(n)) return fallback;
  return Math.max(min, Math.min(max, n));
}

async function toggleHotSnapshot(val: boolean) {
  try {
    await settingsStore.update({ hotSnapshotEnabled: val });
    toast.flash(val ? "已开启局内 5s 防抖自动热备" : "已关闭局内自动热备", "info");
  } catch (err) {
    toast.push(`更新失败：${extractErrorMessage(err)}`, "error");
  }
}

async function toggleAutoSyncBeforeLaunch(val: boolean) {
  try {
    await settingsStore.update({ autoSyncBeforeLaunch: val });
    toast.flash(
      val ? "已开启启动游戏前自动快进同步云端存档" : "已关闭启动前自动云同步",
      "info",
    );
  } catch (err) {
    toast.push(`更新失败：${extractErrorMessage(err)}`, "error");
  }
}

async function toggleAutoSyncOnExit(val: boolean) {
  try {
    await settingsStore.update({ autoSyncOnExit: val });
    toast.flash(val ? "已开启关闭游戏后自动同步云端存档" : "已关闭游戏退出自动同步云端", "info");
  } catch (err) {
    toast.push(`更新失败：${extractErrorMessage(err)}`, "error");
  }
}

async function saveNumericPolicy() {
  const cur = settingsStore.settings;
  const hotSnapshotCooldownSec = parseBoundedInt(
    cooldownSecInput.value,
    cur.hotSnapshotCooldownSec,
    15,
    3600,
  );
  const keep_versions_per_branch = parseBoundedInt(
    keepVersionsInput.value,
    cur.retentionPolicy.keep_versions_per_branch,
    1,
    500,
  );
  const keep_autosaves_per_game = parseBoundedInt(
    keepAutosavesInput.value,
    cur.retentionPolicy.keep_autosaves_per_game,
    1,
    200,
  );
  const deviceName = deviceNameInput.value.trim() || cur.deviceName;
  try {
    await settingsStore.update({
      hotSnapshotCooldownSec,
      retentionPolicy: {
        ...cur.retentionPolicy,
        keep_versions_per_branch,
        keep_autosaves_per_game,
      },
      deviceName,
    });
    toast.flash("设置已持久化保存", "success");
  } catch (err) {
    toast.push(`保存失败：${extractErrorMessage(err)}`, "error");
  }
}
</script>

<template>
  <div class="space-y-4 rounded-xl border border-slate-800 bg-surface p-5 text-xs">
    <div class="flex items-center justify-between gap-3">
      <div>
        <h2 class="flex items-center gap-1.5 text-sm font-semibold text-white">
          <Sparkles :size="15" class="text-live" />
          游戏中无锁自动热备 (Hot Snapshot)
        </h2>
        <p class="mt-0.5 text-slate-400">
          文件写入安静 5 秒后自动提交 autosave 快照，防坏档与游戏崩溃回档。
        </p>
      </div>
      <SwitchRoot
        :model-value="settingsStore.settings.hotSnapshotEnabled"
        data-testid="switch-hot-snapshot"
        class="relative h-6 w-11 shrink-0 rounded-full bg-slate-700 transition data-[state=checked]:bg-guard cursor-pointer"
        @update:model-value="toggleHotSnapshot"
      >
        <SwitchThumb
          class="block h-5 w-5 translate-x-0.5 rounded-full bg-white shadow transition data-[state=checked]:translate-x-5"
        />
      </SwitchRoot>
    </div>

    <div class="flex items-center justify-between gap-3 border-t border-slate-800 pt-4">
      <div>
        <h2 class="flex items-center gap-1.5 text-sm font-semibold text-white">
          <CloudDownload :size="15" class="text-live" />
          启动游戏前自动同步云端最新存档（多机无缝切换）
        </h2>
        <p class="mt-0.5 text-slate-400">
          点击「启动游戏」前轻量检查云端：若另一台电脑上传了新档则自动拉取并应用，若双端分叉则拦截裁决；断网或超时 6 秒自动跳过，不影响离线游玩。
        </p>
      </div>
      <SwitchRoot
        :model-value="settingsStore.settings.autoSyncBeforeLaunch"
        data-testid="switch-auto-sync-before-launch"
        class="relative h-6 w-11 shrink-0 rounded-full bg-slate-700 transition data-[state=checked]:bg-guard cursor-pointer"
        @update:model-value="toggleAutoSyncBeforeLaunch"
      >
        <SwitchThumb
          class="block h-5 w-5 translate-x-0.5 rounded-full bg-white shadow transition data-[state=checked]:translate-x-5"
        />
      </SwitchRoot>
    </div>

    <div class="flex items-center justify-between gap-3 border-t border-slate-800 pt-4">
      <div>
        <h2 class="flex items-center gap-1.5 text-sm font-semibold text-white">
          <CloudUpload :size="15" class="text-brand" />
          关闭游戏后自动同步云端
        </h2>
        <p class="mt-0.5 text-slate-400">
          游戏退出并提交本地新快照后，后台自动增量推送到已启用的云端远端（若发生多机分叉则自动保留冲突分支）。
        </p>
      </div>
      <SwitchRoot
        :model-value="settingsStore.settings.autoSyncOnExit"
        data-testid="switch-auto-sync-on-exit"
        class="relative h-6 w-11 shrink-0 rounded-full bg-slate-700 transition data-[state=checked]:bg-guard cursor-pointer"
        @update:model-value="toggleAutoSyncOnExit"
      >
        <SwitchThumb
          class="block h-5 w-5 translate-x-0.5 rounded-full bg-white shadow transition data-[state=checked]:translate-x-5"
        />
      </SwitchRoot>
    </div>

    <div class="grid grid-cols-1 gap-3 border-t border-slate-800 pt-4 md:grid-cols-3">
      <label class="space-y-1">
        <span class="text-slate-400">热备冷却时间 (秒)</span>
        <input
          v-model="cooldownSecInput"
          data-testid="input-cooldown-sec"
          type="number"
          min="15"
          class="w-full rounded-lg border border-slate-700 bg-canvas px-3 py-1.5 text-white"
        />
      </label>
      <label class="space-y-1">
        <span class="text-slate-400">每分支保留正式快照数</span>
        <input
          v-model="keepVersionsInput"
          data-testid="input-keep-versions"
          type="number"
          min="1"
          class="w-full rounded-lg border border-slate-700 bg-canvas px-3 py-1.5 text-white"
        />
      </label>
      <label class="space-y-1">
        <span class="text-slate-400">单游戏保留热备数</span>
        <input
          v-model="keepAutosavesInput"
          data-testid="input-keep-autosaves"
          type="number"
          min="1"
          class="w-full rounded-lg border border-slate-700 bg-canvas px-3 py-1.5 text-white"
        />
      </label>
    </div>

    <div class="flex items-end justify-between gap-3">
      <label class="w-64 space-y-1">
        <span class="text-slate-400">本机设备名称（用于多机分支标记）</span>
        <input
          v-model="deviceNameInput"
          data-testid="input-device-name"
          type="text"
          class="w-full rounded-lg border border-slate-700 bg-canvas px-3 py-1.5 text-white"
        />
      </label>
      <button
        type="button"
        data-testid="save-numeric-policy-btn"
        class="rounded-lg bg-brand px-4 py-2 font-semibold text-white hover:bg-blue-500 cursor-pointer"
        @click="saveNumericPolicy"
      >
        保存策略
      </button>
    </div>
  </div>
</template>
