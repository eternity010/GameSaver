<script setup lang="ts">
import { open } from "@tauri-apps/plugin-dialog";
import { SwitchRoot, SwitchThumb } from "reka-ui";
import {
  CloudUpload,
  Database,
  FolderArchive,
  FolderOpen,
  HardDrive,
  RefreshCw,
  ShieldCheck,
  Sparkles,
  Wrench,
} from "lucide-vue-next";
import { ref, watch } from "vue";
import type { VerifyAndGcResult } from "../../api/types";
import { useSessionStore } from "../../stores/session";
import { useSettingsStore } from "../../stores/settings";
import { useToastStore } from "../../stores/toast";
import { useVaultStore } from "../../stores/vault";
import { extractErrorMessage, formatBytes, formatUnixTime } from "../../utils/format";

const settingsStore = useSettingsStore();
const session = useSessionStore();
const vault = useVaultStore();
const toast = useToastStore();

const scrubbing = ref(false);
const lastScrub = ref<VerifyAndGcResult | null>(null);
const managedRootInput = ref("");
const cooldownSecInput = ref("60");
const keepVersionsInput = ref("20");
const keepAutosavesInput = ref("10");
const deviceNameInput = ref("");

watch(
  () => settingsStore.settings,
  (s) => {
    managedRootInput.value = s.managedLibraryRoot ?? "";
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
    toast.push(val ? "已开启局内 5s 防抖自动热备" : "已关闭局内自动热备", "info");
  } catch (err) {
    toast.push(`更新失败：${extractErrorMessage(err)}`, "error");
  }
}

async function toggleAutoSyncOnExit(val: boolean) {
  try {
    await settingsStore.update({ autoSyncOnExit: val });
    toast.push(
      val ? "已开启关闭游戏后自动同步云端存档" : "已关闭游戏退出自动同步云端",
      "info",
    );
  } catch (err) {
    toast.push(`更新失败：${extractErrorMessage(err)}`, "error");
  }
}

async function toggleBodyExt(val: boolean) {
  try {
    await settingsStore.update({ bodyArchiveExtensionEnabled: val });
    toast.push(
      val ? "已启用「本体云库」单机游戏商店" : "已隐藏「本体云库」导航入口",
      "info",
    );
  } catch (err) {
    toast.push(`更新失败：${extractErrorMessage(err)}`, "error");
  }
}

async function saveManagedRoot() {
  try {
    const trimmed = managedRootInput.value.trim();
    await settingsStore.update({ managedLibraryRoot: trimmed || null });
    toast.push(
      trimmed ? `统一单机游戏库根目录已设为 ${trimmed}` : "已清空统一单机游戏库根目录",
      "success",
    );
  } catch (err) {
    toast.push(`保存目录失败：${extractErrorMessage(err)}`, "error");
  }
}

async function pickManagedRoot() {
  try {
    const picked = await open({
      directory: true,
      multiple: false,
      title: "选择统一单机游戏库根目录",
    });
    if (typeof picked === "string" && picked) {
      managedRootInput.value = picked;
      await saveManagedRoot();
    }
  } catch (err) {
    toast.push(`打开目录选择器失败：${extractErrorMessage(err)}`, "error");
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
    toast.push("设置已持久化保存", "success");
  } catch (err) {
    toast.push(`保存失败：${extractErrorMessage(err)}`, "error");
  }
}

async function runScrubAndGc() {
  scrubbing.value = true;
  try {
    lastScrub.value = await vault.verifyAndGc(true);
    toast.push(
      `金库校验完成：检查 ${lastScrub.value.scrub.checked_objects} 个 CAS 对象，回收 ${formatBytes(lastScrub.value.gc?.reclaimed_bytes ?? 0)}`,
      "success",
    );
  } catch (err) {
    toast.push(`校验失败：${extractErrorMessage(err)}`, "error");
  } finally {
    scrubbing.value = false;
  }
}
</script>

<template>
  <section class="flex-1 overflow-y-auto p-6">
    <div class="mx-auto max-w-4xl space-y-5">
      <div>
        <h1 class="text-xl font-semibold text-white">系统与守护设置</h1>
        <p class="mt-1 text-xs text-slate-400">
          三层权限隔离架构：常驻 ETW 守护服务只读遥测，客户端与游戏始终以普通用户权限运行。
        </p>
      </div>

      <!-- ETW 守护服务状态 -->
      <div class="rounded-xl border border-slate-800 bg-surface p-5">
        <div class="flex flex-wrap items-center justify-between gap-3">
          <div>
            <h2 class="flex items-center gap-1.5 text-sm font-semibold text-white">
              <ShieldCheck :size="15" class="text-guard" />
              只读 ETW 守护服务 (gamesaver-daemon)
            </h2>
            <p class="mt-1 text-xs text-slate-400">
              当前状态：
              <strong class="text-slate-200">{{ session.daemon.status }}</strong>
              <span v-if="session.daemon.verifiedUserSid" class="ml-2 font-mono text-[11px] text-slate-500">
                SID {{ session.daemon.verifiedUserSid }}
              </span>
            </p>
          </div>
          <button
            type="button"
            class="flex items-center gap-1.5 rounded-lg border border-slate-700 bg-elevated px-3.5 py-2 text-xs text-slate-200 hover:bg-slate-700 cursor-pointer"
            @click="session.reconnect()"
          >
            <RefreshCw :size="13" />
            重新连接命名管道
          </button>
        </div>
      </div>

      <!-- 热备与保留策略 -->
      <div class="space-y-4 rounded-xl border border-slate-800 bg-surface p-5 text-xs">
        <div class="flex items-center justify-between">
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
            class="relative h-6 w-11 rounded-full bg-slate-700 transition data-[state=checked]:bg-guard cursor-pointer"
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

      <!-- 双轨制：统一单机托管库与本体云库商店 -->
      <div class="space-y-4 rounded-xl border border-slate-800 bg-surface p-5 text-xs">
        <div class="flex items-center justify-between gap-3">
          <div>
            <h2 class="flex items-center gap-1.5 text-sm font-semibold text-white">
              <FolderArchive :size="15" class="text-brand" />
              单机统一托管库 & 本体云库商店
            </h2>
            <p class="mt-0.5 text-slate-400">
              Steam / Epic / GOG 官方平台保持原地零拷贝；非官方免安装单机游戏可统一复制到托管目录管理并支持云端商店一键安装。
            </p>
          </div>
          <SwitchRoot
            :model-value="settingsStore.settings.bodyArchiveExtensionEnabled"
            data-testid="switch-body-ext"
            class="relative h-6 w-11 shrink-0 rounded-full bg-slate-700 transition data-[state=checked]:bg-brand cursor-pointer"
            @update:model-value="toggleBodyExt"
          >
            <SwitchThumb
              class="block h-5 w-5 translate-x-0.5 rounded-full bg-white shadow transition data-[state=checked]:translate-x-5"
            />
          </SwitchRoot>
        </div>

        <div class="space-y-2 border-t border-slate-800 pt-4">
          <label class="flex items-center gap-1.5 font-medium text-slate-300">
            <HardDrive :size="13" class="text-live" />
            统一单机游戏库根目录（导入单机本体时自动复制至此，保留原目录备份）
          </label>
          <div class="flex flex-wrap gap-2">
            <input
              v-model="managedRootInput"
              data-testid="managed-library-root-input"
              type="text"
              placeholder="例如：E:\GameSaverLibrary"
              class="min-w-64 flex-1 rounded-lg border border-slate-700 bg-canvas px-3 py-1.5 font-mono text-white placeholder:text-slate-500"
              @keyup.enter="saveManagedRoot"
            />
            <button
              type="button"
              class="inline-flex items-center gap-1 rounded-lg border border-slate-700 bg-elevated px-3 py-1.5 text-slate-200 hover:bg-slate-700 cursor-pointer"
              @click="pickManagedRoot"
            >
              <FolderOpen :size="13" />
              浏览目录
            </button>
            <button
              type="button"
              data-testid="save-managed-root-btn"
              class="rounded-lg bg-brand px-4 py-1.5 font-semibold text-white hover:bg-blue-500 cursor-pointer"
              @click="saveManagedRoot"
            >
              保存目录
            </button>
          </div>
        </div>
      </div>

      <!-- 知识库与金库完整性 -->
      <div class="rounded-xl border border-slate-800 bg-surface p-5 text-xs">
        <div class="flex flex-wrap items-center justify-between gap-3">
          <div>
            <h2 class="flex items-center gap-1.5 text-sm font-semibold text-white">
              <Database :size="15" class="text-slate-300" />
              L0 Ludusavi 知识库与 CAS 金库体检
            </h2>
            <p class="mt-1 text-slate-400">
              内置 L0 规则条目：
              <strong class="text-slate-200">{{ settingsStore.manifestInfo?.entryCount ?? 0 }}</strong>
              <span v-if="settingsStore.manifestInfo?.compiledAt" class="ml-2 text-slate-500">
                编译时间 {{ formatUnixTime(settingsStore.manifestInfo.compiledAt) }}
              </span>
            </p>
          </div>
          <button
            type="button"
            :disabled="scrubbing"
            class="flex items-center gap-1.5 rounded-lg border border-slate-700 bg-elevated px-3.5 py-2 font-medium text-slate-200 hover:bg-slate-700 disabled:opacity-50 cursor-pointer"
            @click="runScrubAndGc"
          >
            <Wrench :size="13" />
            {{ scrubbing ? "正在校验 BLAKE3 与 GC..." : "一键金库校验与垃圾回收" }}
          </button>
        </div>

        <div
          v-if="lastScrub"
          class="mt-3 rounded-lg border border-slate-800 bg-canvas p-3 font-mono text-[11px] text-slate-300"
        >
          已校验快照 {{ lastScrub.scrub.checked_snapshots }} · CAS 对象
          {{ lastScrub.scrub.checked_objects }} · 损坏
          {{ lastScrub.scrub.corrupted_objects.length }} · 缺失
          {{ lastScrub.scrub.missing_objects.length }} · 回收空间
          {{ formatBytes(lastScrub.gc?.reclaimed_bytes ?? 0) }}
        </div>
      </div>
    </div>
  </section>
</template>
