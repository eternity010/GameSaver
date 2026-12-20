<script setup lang="ts">
import { Lock, RefreshCw, Shield, Unlock } from "lucide-vue-next";
import { computed } from "vue";
import { useSessionStore } from "../../stores/session";
import { useSyncStore } from "../../stores/sync";
import { formatBytes } from "../../utils/format";

const session = useSessionStore();
const sync = useSyncStore();

const latestFeed = computed(() => session.recentFeed[0] ?? null);

const daemonLabel = computed(() => {
  switch (session.daemon.status) {
    case "connected":
      return `Daemon 内核遥测就绪${session.daemon.rssBytes ? ` (${formatBytes(session.daemon.rssBytes)})` : ""}`;
    case "reconnecting":
      return "正在重连 Daemon...";
    case "service_missing":
      return "Daemon 服务未运行";
    default:
      return "Daemon 未连接";
  }
});
</script>

<template>
  <footer
    class="flex h-7 shrink-0 items-center justify-between border-t border-slate-800/80 bg-rail px-3 text-[11px] text-slate-400"
  >
    <div class="flex items-center gap-2">
      <span
        class="h-2 w-2 rounded-full"
        :class="
          session.daemon.status === 'connected'
            ? 'bg-guard'
            : session.daemon.status === 'reconnecting'
              ? 'bg-live animate-pulse'
              : 'bg-slate-600'
        "
      />
      <span>{{ daemonLabel }}</span>
      <button
        v-if="session.daemon.status !== 'connected'"
        type="button"
        class="inline-flex items-center gap-1 rounded px-1.5 py-0.5 text-[10px] text-blue-300 hover:bg-elevated cursor-pointer"
        @click="session.reconnect()"
      >
        <RefreshCw :size="10" />
        重连
      </button>
    </div>

    <div class="truncate px-4 text-slate-300">
      <span v-if="latestFeed">
        最近动态：{{ latestFeed.gameId }} · {{ latestFeed.message }}
      </span>
      <span v-else class="text-slate-500">
        零拷贝原地守护 · 脱离平台启动亦可自动捕获
      </span>
    </div>

    <div class="flex items-center gap-2">
      <template v-if="sync.primaryRemote">
        <Lock v-if="sync.primaryRemote.e2eEnabled" :size="12" class="text-guard" />
        <Unlock v-else :size="12" class="text-slate-500" />
        <span>{{ sync.primaryRemote.name }} ({{ sync.primaryRemote.driver }})</span>
      </template>
      <template v-else>
        <Shield :size="12" class="text-slate-500" />
        <span>本地优先</span>
      </template>
    </div>
  </footer>
</template>
