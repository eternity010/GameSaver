<script setup lang="ts">
import { SwitchRoot, SwitchThumb } from "reka-ui";
import {
  Database,
  FolderArchive,
  RefreshCw,
  ShieldCheck,
  Sparkles,
  Wrench,
} from "lucide-vue-next";
import { ref } from "vue";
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

async function toggleHotSnapshot(val: boolean) {
  try {
    await settingsStore.update({ hotSnapshotEnabled: val });
    toast.push(val ? "已开启局内 5s 防抖自动热备" : "已关闭局内自动热备", "info");
  } catch (err) {
    toast.push(`更新失败：${extractErrorMessage(err)}`, "error");
  }
}

async function toggleBodyExt(val: boolean) {
  try {
    await settingsStore.update({ bodyArchiveExtensionEnabled: val });
    toast.push(
      val ? "已启用「便携版本体云库」可选扩展" : "已隐藏「便携版本体云库」可选扩展",
      "info",
    );
  } catch (err) {
    toast.push(`更新失败：${extractErrorMessage(err)}`, "error");
  }
}

async function saveNumericPolicy() {
  try {
    await settingsStore.update({
      hotSnapshotCooldownSec: settingsStore.settings.hotSnapshotCooldownSec,
      retentionPolicy: { ...settingsStore.settings.retentionPolicy },
      deviceName: settingsStore.settings.deviceName,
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

        <div class="grid grid-cols-1 gap-3 border-t border-slate-800 pt-4 md:grid-cols-3">
          <label class="space-y-1">
            <span class="text-slate-400">热备冷却时间 (秒)</span>
            <input
              v-model.number="settingsStore.settings.hotSnapshotCooldownSec"
              type="number"
              min="15"
              class="w-full rounded-lg border border-slate-700 bg-canvas px-3 py-1.5 text-white"
            />
          </label>
          <label class="space-y-1">
            <span class="text-slate-400">每分支保留正式快照数</span>
            <input
              v-model.number="settingsStore.settings.retentionPolicy.keep_versions_per_branch"
              type="number"
              min="1"
              class="w-full rounded-lg border border-slate-700 bg-canvas px-3 py-1.5 text-white"
            />
          </label>
          <label class="space-y-1">
            <span class="text-slate-400">单游戏保留热备数</span>
            <input
              v-model.number="settingsStore.settings.retentionPolicy.keep_autosaves_per_game"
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
              v-model="settingsStore.settings.deviceName"
              type="text"
              class="w-full rounded-lg border border-slate-700 bg-canvas px-3 py-1.5 text-white"
            />
          </label>
          <button
            type="button"
            class="rounded-lg bg-brand px-4 py-2 font-semibold text-white hover:bg-blue-500 cursor-pointer"
            @click="saveNumericPolicy"
          >
            保存策略
          </button>
        </div>
      </div>

      <!-- 可选本体云库扩展开关 (ADR-007) -->
      <div class="flex items-center justify-between rounded-xl border border-slate-800 bg-surface p-5 text-xs">
        <div>
          <h2 class="flex items-center gap-1.5 text-sm font-semibold text-white">
            <FolderArchive :size="15" class="text-brand" />
            便携版免安装本体云库扩展 (Body Archive Ext)
          </h2>
          <p class="mt-0.5 text-slate-400">
            默认关闭以保持主流程纯净零拷贝；开启后将在顶部导航显示「本体云库」，支持纯净本体打包与云端安装。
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
