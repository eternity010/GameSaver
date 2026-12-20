<script setup lang="ts">
import {
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogOverlay,
  AlertDialogPortal,
  AlertDialogRoot,
  AlertDialogTitle,
} from "reka-ui";
import {
  AlertTriangle,
  CheckCircle2,
  Cloud,
  Loader2,
  Lock,
  LockOpen,
  PlugZap,
  RotateCcw,
  ShieldCheck,
  Trash2,
} from "lucide-vue-next";
import { ref } from "vue";
import type { SyncRemoteSummary } from "../../api/types";
import { useSyncStore } from "../../stores/sync";
import { useToastStore } from "../../stores/toast";
import { extractErrorMessage } from "../../utils/format";

const sync = useSyncStore();
const toast = useToastStore();

const unlockTargetId = ref<string | null>(null);
const unlockPassphrase = ref("");
const unlocking = ref(false);
const testingId = ref<string | null>(null);

const confirmOpen = ref(false);
const pendingAction = ref<
  { kind: "delete"; remote: SyncRemoteSummary } | { kind: "reset_repo"; remote: SyncRemoteSummary } | null
>(null);

function requestAction(kind: "delete" | "reset_repo", remote: SyncRemoteSummary) {
  pendingAction.value = { kind, remote };
  confirmOpen.value = true;
}

async function handleUnlock(remoteId: string) {
  if (!unlockPassphrase.value) return;
  unlocking.value = true;
  try {
    const res = await sync.unlockE2e(remoteId, unlockPassphrase.value);
    unlockPassphrase.value = "";
    unlockTargetId.value = null;
    toast.push(
      res.recoveryKey
        ? "已初始化零知识加密远端，请务必离线保存上方 32 字节恢复密钥"
        : "零知识加密远端已解锁",
      "success",
    );
  } catch (err) {
    toast.push(`解锁失败：${extractErrorMessage(err)}`, "error");
  } finally {
    unlocking.value = false;
  }
}

async function handleTest(remoteId: string) {
  testingId.value = remoteId;
  try {
    const rep = await sync.testRemote(remoteId);
    toast.push(rep.message, rep.modeMismatch ? "warn" : "success");
  } catch (err) {
    toast.push(`连通性检测失败：${extractErrorMessage(err)}`, "error");
  } finally {
    testingId.value = null;
  }
}

async function executeConfirmed() {
  if (!pendingAction.value) return;
  const act = pendingAction.value;
  confirmOpen.value = false;
  pendingAction.value = null;
  try {
    if (act.kind === "delete") {
      await sync.deleteRemote(act.remote.remoteId);
      toast.push(`已删除远端「${act.remote.name}」（不影响网盘已有文件）`, "info");
    } else {
      await sync.resetRemoteRepo(act.remote.remoteId);
      toast.push("已清除云端旧仓库标记，现在可直接按当前模式同步", "success");
    }
  } catch (err) {
    toast.push(`操作失败：${extractErrorMessage(err)}`, "error");
  }
}
</script>

<template>
  <div class="space-y-3">
    <h2 class="text-xs font-semibold uppercase tracking-wider text-slate-400">
      已配置的云端远端 ({{ sync.remotes.length }})
    </h2>

    <div
      v-if="!sync.remotes.length"
      class="rounded-xl border border-dashed border-slate-800 bg-surface/60 p-8 text-center text-xs text-slate-500"
    >
      尚未配置云同步远端，可在下方一键授权百度网盘或添加 WebDAV / S3 / 本地 NAS。
    </div>

    <div v-else class="grid grid-cols-1 gap-3 md:grid-cols-2">
      <div
        v-for="r in sync.remotes"
        :key="r.remoteId"
        :data-testid="`remote-card-${r.remoteId}`"
        :class="[
          'space-y-3 rounded-xl border p-4 text-xs transition',
          sync.selectedRemoteId === r.remoteId
            ? 'border-brand/70 bg-surface'
            : 'border-slate-800 bg-surface/70',
        ]"
      >
        <div class="flex items-center justify-between gap-2">
          <button
            type="button"
            class="flex items-center gap-2 text-left font-semibold text-white cursor-pointer"
            @click="sync.selectedRemoteId = r.remoteId"
          >
            <Cloud :size="15" class="text-live" />
            <span>{{ r.name }}</span>
            <span
              v-if="sync.selectedRemoteId === r.remoteId"
              class="rounded bg-brand/20 px-1.5 py-0.5 text-[10px] font-medium text-blue-300"
            >
              当前默认
            </span>
          </button>

          <div class="flex items-center gap-1.5">
            <span class="rounded bg-elevated px-2 py-0.5 text-[10px] uppercase text-slate-300">
              {{ r.driver }}
            </span>
            <button
              type="button"
              :data-testid="`delete-remote-${r.remoteId}`"
              title="删除此远端配置"
              class="rounded p-1 text-slate-400 hover:bg-danger/15 hover:text-danger cursor-pointer"
              @click="requestAction('delete', r)"
            >
              <Trash2 :size="14" />
            </button>
          </div>
        </div>

        <div class="flex flex-wrap items-center justify-between gap-2">
          <span
            v-if="r.e2eEnabled && !r.e2eUnlocked"
            class="inline-flex items-center gap-1 text-warn"
          >
            <Lock :size="12" />
            E2E 锁定（需输入口令解锁）
          </span>
          <span v-else-if="r.e2eEnabled" class="inline-flex items-center gap-1 text-guard">
            <ShieldCheck :size="12" />
            E2E 端到端加密已解锁
          </span>
          <span v-else class="inline-flex items-center gap-1 text-emerald-300">
            <LockOpen :size="12" />
            明文传输（免口令直连）
          </span>

          <div class="flex items-center gap-1.5">
            <button
              type="button"
              :disabled="testingId === r.remoteId"
              :data-testid="`test-remote-${r.remoteId}`"
              class="inline-flex items-center gap-1 rounded-md border border-slate-700 bg-elevated px-2.5 py-1 text-[11px] text-slate-200 hover:bg-slate-700 disabled:opacity-50 cursor-pointer"
              @click="handleTest(r.remoteId)"
            >
              <Loader2 v-if="testingId === r.remoteId" :size="11" class="animate-spin" />
              <PlugZap v-else :size="11" class="text-live" />
              测试连接
            </button>

            <button
              v-if="r.e2eEnabled && !r.e2eUnlocked"
              type="button"
              class="rounded-md bg-warn px-2.5 py-1 font-semibold text-slate-950 hover:bg-amber-400 cursor-pointer"
              @click="unlockTargetId = r.remoteId"
            >
              输入口令解锁
            </button>
          </div>
        </div>

        <!-- 连通性与仓库模式诊断结果 -->
        <div
          v-if="sync.healthByRemote[r.remoteId]"
          :class="[
            'flex flex-wrap items-center justify-between gap-2 rounded-lg border px-3 py-2 text-[11px]',
            sync.healthByRemote[r.remoteId].modeMismatch
              ? 'border-warn/40 bg-warn/10 text-amber-200'
              : 'border-slate-800 bg-canvas text-slate-300',
          ]"
        >
          <span class="flex items-center gap-1.5">
            <AlertTriangle
              v-if="sync.healthByRemote[r.remoteId].modeMismatch"
              :size="13"
              class="shrink-0 text-warn"
            />
            <CheckCircle2 v-else :size="13" class="shrink-0 text-guard" />
            {{ sync.healthByRemote[r.remoteId].message }}
          </span>
          <button
            v-if="sync.healthByRemote[r.remoteId].modeMismatch"
            type="button"
            :data-testid="`reset-repo-${r.remoteId}`"
            class="inline-flex shrink-0 items-center gap-1 rounded bg-warn px-2 py-1 font-semibold text-slate-950 hover:bg-amber-400 cursor-pointer"
            @click="requestAction('reset_repo', r)"
          >
            <RotateCcw :size="11" />
            重置云端标记
          </button>
        </div>

        <div v-if="unlockTargetId === r.remoteId" class="flex gap-2">
          <input
            v-model="unlockPassphrase"
            type="password"
            placeholder="输入同步口令 (Argon2id)"
            class="flex-1 rounded-md border border-slate-700 bg-canvas px-2.5 py-1.5 text-xs text-white focus:border-brand focus:outline-none"
            @keyup.enter="handleUnlock(r.remoteId)"
          />
          <button
            type="button"
            :disabled="unlocking"
            class="rounded-md bg-brand px-3 py-1.5 font-semibold text-white hover:bg-blue-500 disabled:opacity-50 cursor-pointer"
            @click="handleUnlock(r.remoteId)"
          >
            解锁
          </button>
        </div>
      </div>
    </div>

    <!-- Reka UI AlertDialog 删除/重置确认 -->
    <AlertDialogRoot v-model:open="confirmOpen">
      <AlertDialogPortal>
        <AlertDialogOverlay class="fixed inset-0 z-40 bg-black/70 backdrop-blur-xs" />
        <AlertDialogContent
          data-testid="remote-confirm-dialog"
          class="fixed left-1/2 top-1/2 z-50 w-full max-w-md -translate-x-1/2 -translate-y-1/2 rounded-xl border border-slate-700 bg-surface p-5 shadow-2xl focus:outline-none"
        >
          <AlertDialogTitle class="text-sm font-semibold text-white">
            {{
              pendingAction?.kind === "delete"
                ? `确认删除远端「${pendingAction.remote.name}」？`
                : `确认重置「${pendingAction?.remote.name}」的云端仓库标记？`
            }}
          </AlertDialogTitle>
          <AlertDialogDescription class="mt-2 text-xs leading-relaxed text-slate-400">
            {{
              pendingAction?.kind === "delete"
                ? "仅移除本机保存的连接与授权配置，不会删除网盘中已有文件，也不影响本地存档快照。"
                : "将删除云端目录下的 gamesaver-v2/repo.json 标记文件，方便从加密模式切换为明文模式（建议仅在尚未上传游戏存档时执行）。"
            }}
          </AlertDialogDescription>
          <div class="mt-5 flex justify-end gap-2">
            <AlertDialogCancel
              class="rounded-lg border border-slate-700 px-3.5 py-1.5 text-xs text-slate-300 hover:bg-elevated cursor-pointer"
            >
              取消
            </AlertDialogCancel>
            <AlertDialogAction
              data-testid="remote-confirm-proceed-btn"
              class="rounded-lg bg-danger px-4 py-1.5 text-xs font-semibold text-white hover:bg-rose-500 cursor-pointer"
              @click="executeConfirmed"
            >
              确认执行
            </AlertDialogAction>
          </div>
        </AlertDialogContent>
      </AlertDialogPortal>
    </AlertDialogRoot>
  </div>
</template>
