<script setup lang="ts">
import { Cloud, KeyRound, Lock, LockOpen, Plus, ShieldCheck } from "lucide-vue-next";
import { ref } from "vue";
import { useSyncStore } from "../../stores/sync";
import { useToastStore } from "../../stores/toast";
import { extractErrorMessage } from "../../utils/format";

const sync = useSyncStore();
const toast = useToastStore();

type DriverChoice = "webdav" | "s3" | "fs" | "baidu";
const driver = ref<DriverChoice>("webdav");
const name = ref("");
const e2eEnabled = ref(true);

const endpoint = ref("");
const root = ref("/GameSaverV2");
const username = ref("");
const password = ref("");
const bucket = ref("");
const region = ref("auto");
const accessKeyId = ref("");
const secretAccessKey = ref("");
const accessToken = ref("");

const saving = ref(false);
const unlockTargetId = ref<string | null>(null);
const unlockPassphrase = ref("");
const unlocking = ref(false);

function buildConfig(): Record<string, unknown> {
  if (driver.value === "fs") {
    return {
      kind: "opendal",
      params: { driver: "fs", root: root.value.trim() },
    };
  }
  if (driver.value === "webdav") {
    return {
      kind: "opendal",
      params: {
        driver: "webdav",
        endpoint: endpoint.value.trim(),
        root: root.value.trim() || null,
        username: username.value.trim(),
        password: password.value,
      },
    };
  }
  if (driver.value === "s3") {
    return {
      kind: "opendal",
      params: {
        driver: "s3",
        bucket: bucket.value.trim(),
        region: region.value.trim() || "auto",
        endpoint: endpoint.value.trim() || null,
        root: root.value.trim() || null,
        access_key_id: accessKeyId.value.trim(),
        secret_access_key: secretAccessKey.value,
      },
    };
  }
  return {
    kind: "baidu",
    params: {
      access_token: accessToken.value.trim(),
      remote_root: root.value.trim() || "/apps/GameSaver/v2",
    },
  };
}

async function handleSaveRemote() {
  if (!name.value.trim()) {
    toast.push("请填写远端名称", "warn");
    return;
  }
  saving.value = true;
  try {
    await sync.saveRemote({
      name: name.value.trim(),
      driver: driver.value,
      config: buildConfig(),
      e2eEnabled: e2eEnabled.value,
      enabled: true,
    });
    toast.push("远端配置已通过 Windows DPAPI 加密保存", "success");
    name.value = "";
    password.value = "";
    secretAccessKey.value = "";
    accessToken.value = "";
  } catch (err) {
    toast.push(`保存远端失败：${extractErrorMessage(err)}`, "error");
  } finally {
    saving.value = false;
  }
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
        ? "已初始化零知识加密远端，请务必离线抄录下方 32 字节恢复密钥！"
        : "零知识加密远端已解锁",
      "success",
    );
  } catch (err) {
    toast.push(`解锁失败：${extractErrorMessage(err)}`, "error");
  } finally {
    unlocking.value = false;
  }
}
</script>

<template>
  <section class="flex-1 overflow-y-auto p-6">
    <div class="mx-auto max-w-5xl space-y-6">
      <div>
        <h1 class="text-xl font-semibold text-white">多云同步与零知识加密中心</h1>
        <p class="mt-1 text-xs text-slate-400">
          支持 Apache OpenDAL（WebDAV / S3 / R2 / OSS / 本地 NAS）与百度网盘 4 MiB 分片适配器；端到端加密在本地完成 ChaCha20-Poly1305 封包，云端永不可见明文。
        </p>
      </div>

      <!-- 首次初始化端到端加密后的一次性恢复密钥提醒 -->
      <div
        v-if="sync.lastRecoveryKey"
        data-testid="recovery-key-banner"
        class="rounded-xl border border-warn/50 bg-warn/10 p-4 text-xs"
      >
        <div class="flex items-center justify-between">
          <span class="flex items-center gap-1.5 font-semibold text-amber-200">
            <KeyRound :size="15" class="text-warn" />
            离线 32 字节恢复密钥（请立即妥善备份）
          </span>
          <button
            type="button"
            class="text-slate-400 hover:text-white cursor-pointer"
            @click="sync.lastRecoveryKey = null"
          >
            我已安全记录
          </button>
        </div>
        <div
          class="mt-2 select-all rounded-lg border border-warn/30 bg-canvas p-3 font-mono text-xs text-white"
        >
          {{ sync.lastRecoveryKey }}
        </div>
      </div>

      <!-- 已配置远端列表 -->
      <div class="space-y-3">
        <h2 class="text-xs font-semibold uppercase tracking-wider text-slate-400">
          已配置的云端远端 ({{ sync.remotes.length }})
        </h2>

        <div
          v-if="!sync.remotes.length"
          class="rounded-xl border border-dashed border-slate-800 bg-surface/60 p-8 text-center text-xs text-slate-500"
        >
          尚未配置云同步远端，可在下方快速添加 WebDAV / S3 / 本地 NAS / 百度网盘。
        </div>

        <div v-else class="grid grid-cols-1 gap-3 md:grid-cols-2">
          <div
            v-for="r in sync.remotes"
            :key="r.remoteId"
            :class="[
              'rounded-xl border p-4 text-xs transition',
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
                {{ r.name }}
              </button>
              <span class="rounded bg-elevated px-2 py-0.5 text-[10px] uppercase text-slate-300">
                {{ r.driver }}
              </span>
            </div>

            <div class="mt-3 flex items-center justify-between">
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
              <span v-else class="inline-flex items-center gap-1 text-slate-400">
                <LockOpen :size="12" />
                明文传输模式
              </span>

              <button
                v-if="r.e2eEnabled && !r.e2eUnlocked"
                type="button"
                class="rounded-md bg-warn px-2.5 py-1 font-semibold text-slate-950 hover:bg-amber-400 cursor-pointer"
                @click="unlockTargetId = r.remoteId"
              >
                输入口令解锁
              </button>
            </div>

            <div v-if="unlockTargetId === r.remoteId" class="mt-3 flex gap-2">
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
      </div>

      <!-- 添加新远端 -->
      <div class="rounded-xl border border-slate-800 bg-surface p-5">
        <h2 class="mb-4 flex items-center gap-1.5 text-sm font-semibold text-white">
          <Plus :size="15" class="text-brand" />
          添加同步远端
        </h2>

        <div class="grid grid-cols-1 gap-3 text-xs md:grid-cols-2">
          <label class="space-y-1">
            <span class="text-slate-400">远端名称</span>
            <input
              v-model="name"
              type="text"
              placeholder="例如：家庭 NAS WebDAV / Cloudflare R2"
              class="w-full rounded-lg border border-slate-700 bg-canvas px-3 py-2 text-white focus:border-brand focus:outline-none"
            />
          </label>

          <label class="space-y-1">
            <span class="text-slate-400">存储驱动</span>
            <select
              v-model="driver"
              class="w-full rounded-lg border border-slate-700 bg-canvas px-3 py-2 text-white focus:border-brand focus:outline-none"
            >
              <option value="webdav">WebDAV (坚果云 / Nextcloud / NAS)</option>
              <option value="s3">S3 兼容对象存储 (R2 / MinIO / OSS)</option>
              <option value="fs">本地文件夹 / SMB 共享盘</option>
              <option value="baidu">百度网盘 (4 MiB 分片适配器)</option>
            </select>
          </label>

          <label v-if="driver === 'webdav' || driver === 's3'" class="space-y-1">
            <span class="text-slate-400">Endpoint URL</span>
            <input
              v-model="endpoint"
              type="text"
              placeholder="https://..."
              class="w-full rounded-lg border border-slate-700 bg-canvas px-3 py-2 font-mono text-white focus:border-brand focus:outline-none"
            />
          </label>

          <label class="space-y-1">
            <span class="text-slate-400">远端根目录</span>
            <input
              v-model="root"
              type="text"
              placeholder="/GameSaverV2 或 D:\NAS\GameSaver"
              class="w-full rounded-lg border border-slate-700 bg-canvas px-3 py-2 font-mono text-white focus:border-brand focus:outline-none"
            />
          </label>

          <template v-if="driver === 'webdav'">
            <label class="space-y-1">
              <span class="text-slate-400">用户名</span>
              <input
                v-model="username"
                type="text"
                class="w-full rounded-lg border border-slate-700 bg-canvas px-3 py-2 text-white focus:border-brand focus:outline-none"
              />
            </label>
            <label class="space-y-1">
              <span class="text-slate-400">应用密码</span>
              <input
                v-model="password"
                type="password"
                class="w-full rounded-lg border border-slate-700 bg-canvas px-3 py-2 text-white focus:border-brand focus:outline-none"
              />
            </label>
          </template>

          <template v-if="driver === 's3'">
            <label class="space-y-1">
              <span class="text-slate-400">Bucket</span>
              <input
                v-model="bucket"
                type="text"
                class="w-full rounded-lg border border-slate-700 bg-canvas px-3 py-2 font-mono text-white focus:border-brand focus:outline-none"
              />
            </label>
            <label class="space-y-1">
              <span class="text-slate-400">Region</span>
              <input
                v-model="region"
                type="text"
                class="w-full rounded-lg border border-slate-700 bg-canvas px-3 py-2 font-mono text-white focus:border-brand focus:outline-none"
              />
            </label>
            <label class="space-y-1">
              <span class="text-slate-400">Access Key ID</span>
              <input
                v-model="accessKeyId"
                type="text"
                class="w-full rounded-lg border border-slate-700 bg-canvas px-3 py-2 font-mono text-white focus:border-brand focus:outline-none"
              />
            </label>
            <label class="space-y-1">
              <span class="text-slate-400">Secret Access Key</span>
              <input
                v-model="secretAccessKey"
                type="password"
                class="w-full rounded-lg border border-slate-700 bg-canvas px-3 py-2 font-mono text-white focus:border-brand focus:outline-none"
              />
            </label>
          </template>

          <label v-if="driver === 'baidu'" class="space-y-1 md:col-span-2">
            <span class="text-slate-400">百度网盘 OAuth Access Token</span>
            <input
              v-model="accessToken"
              type="password"
              class="w-full rounded-lg border border-slate-700 bg-canvas px-3 py-2 font-mono text-white focus:border-brand focus:outline-none"
            />
          </label>
        </div>

        <div class="mt-4 flex flex-wrap items-center justify-between gap-3 border-t border-slate-800 pt-4">
          <label class="flex cursor-pointer items-center gap-2 text-xs text-slate-300">
            <input v-model="e2eEnabled" type="checkbox" class="h-4 w-4 accent-blue-500" />
            启用零知识端到端加密（Argon2id + ChaCha20-Poly1305，推荐开启）
          </label>

          <button
            type="button"
            :disabled="saving"
            class="rounded-lg bg-brand px-4 py-2 text-xs font-semibold text-white hover:bg-blue-500 disabled:opacity-50 cursor-pointer"
            @click="handleSaveRemote"
          >
            {{ saving ? "加密保存中..." : "加密保存远端" }}
          </button>
        </div>
      </div>
    </div>
  </section>
</template>
