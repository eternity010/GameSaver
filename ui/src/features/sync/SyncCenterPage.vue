<script setup lang="ts">
import { KeyRound, Plus } from "lucide-vue-next";
import { ref, watch } from "vue";
import { useBodyStore } from "../../stores/bodyStore";
import { useLibraryStore } from "../../stores/library";
import { useSyncStore } from "../../stores/sync";
import { useToastStore } from "../../stores/toast";
import { extractErrorMessage } from "../../utils/format";
import BaiduOAuthFields, { type BaiduAuthState } from "./BaiduOAuthFields.vue";
import CloudCatalogSection from "./CloudCatalogSection.vue";
import RemoteListSection from "./RemoteListSection.vue";

const bodyStore = useBodyStore();
const library = useLibraryStore();
const sync = useSyncStore();
const toast = useToastStore();

type DriverChoice = "baidu" | "webdav" | "s3" | "fs";
const driver = ref<DriverChoice>("baidu");
const name = ref("");
const e2eEnabled = ref(false);

const endpoint = ref("");
const root = ref("/apps/GameSaver/v2");
const username = ref("");
const password = ref("");
const bucket = ref("");
const region = ref("auto");
const accessKeyId = ref("");
const secretAccessKey = ref("");
const baiduAuth = ref<BaiduAuthState>({
  appKey: "",
  secretKey: "",
  redirectUri: "http://127.0.0.1:49173/baidu/oauth/callback",
  accessToken: "",
  refreshToken: null,
  expiresAtUnix: null,
});

watch(driver, (next) => {
  if (next === "baidu" && root.value === "/GameSaverV2") {
    root.value = "/apps/GameSaver/v2";
  } else if (next !== "baidu" && root.value === "/apps/GameSaver/v2") {
    root.value = "/GameSaverV2";
  }
});

const saving = ref(false);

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
      access_token: baiduAuth.value.accessToken.trim(),
      remote_root: root.value.trim() || "/apps/GameSaver/v2",
      app_key: baiduAuth.value.appKey.trim() || null,
      secret_key: baiduAuth.value.secretKey.trim() || null,
      refresh_token: baiduAuth.value.refreshToken,
      expires_at_unix: baiduAuth.value.expiresAtUnix,
    },
  };
}

async function handleSaveRemote() {
  if (!name.value.trim()) {
    toast.push("请填写远端名称", "warn");
    return;
  }
  if (driver.value === "baidu" && !baiduAuth.value.accessToken.trim()) {
    toast.push("请先点击「一键打开浏览器授权百度网盘」获取访问令牌", "warn");
    return;
  }
  saving.value = true;
  try {
    const saved = await sync.saveRemote({
      name: name.value.trim(),
      driver: driver.value,
      config: buildConfig(),
      e2eEnabled: e2eEnabled.value,
      enabled: true,
    });
    toast.push("远端配置已通过 Windows DPAPI 安全保存", "success");
    // 新机器首次接入明文云端后，自动拉取云端全库到「游戏库 → 未安装」
    if (saved && (!saved.e2eEnabled || saved.e2eUnlocked)) {
      void bodyStore
        .hydrateCloudLibrary(saved.remoteId, { forceRefreshBodies: true })
        .then(async (rep) => {
          await library.loadGames();
          if (rep.totalCloudGames > 0) {
            toast.push(
              `已自动同步云端 ${rep.totalCloudGames} 款游戏（新入库 ${rep.newlyRegistered} 款），可在「游戏库 → 未安装」一键安装`,
              "success",
              5500,
            );
          }
        })
        .catch(() => {});
    }
    name.value = "";
    password.value = "";
    secretAccessKey.value = "";
    baiduAuth.value = {
      appKey: "",
      secretKey: "",
      redirectUri: "http://127.0.0.1:49173/baidu/oauth/callback",
      accessToken: "",
      refreshToken: null,
      expiresAtUnix: null,
    };
  } catch (err) {
    toast.push(`保存远端失败：${extractErrorMessage(err)}`, "error");
  } finally {
    saving.value = false;
  }
}
</script>

<template>
  <section class="flex-1 overflow-y-auto p-6">
    <div class="mx-auto max-w-5xl space-y-6">
      <div>
        <h1 class="text-xl font-semibold text-white">云同步中心</h1>
        <p class="mt-1 text-xs text-slate-400">
          支持百度网盘（4 MiB 分片 + 自动续期）与 WebDAV / S3 / R2 / 本地 NAS；默认免口令明文直连，也支持按需开启零知识端到端加密。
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

      <!-- 已配置远端管理区（删除 / 测试连接 / 重置云端标记 / 设为默认） -->
      <RemoteListSection />

      <!-- 跨机游戏目录与已识别存档规则同步 -->
      <CloudCatalogSection />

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
              data-testid="remote-name-input"
              type="text"
              placeholder="例如：我的百度网盘 / 家庭 NAS"
              class="w-full rounded-lg border border-slate-700 bg-canvas px-3 py-2 text-white focus:border-brand focus:outline-none"
            />
          </label>

          <label class="space-y-1">
            <span class="text-slate-400">存储驱动</span>
            <select
              v-model="driver"
              class="w-full rounded-lg border border-slate-700 bg-canvas px-3 py-2 text-white focus:border-brand focus:outline-none"
            >
              <option value="baidu">百度网盘 (4 MiB 分片适配器)</option>
              <option value="webdav">WebDAV (坚果云 / Nextcloud / NAS)</option>
              <option value="s3">S3 兼容对象存储 (R2 / MinIO / OSS)</option>
              <option value="fs">本地文件夹 / SMB 共享盘</option>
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
              placeholder="/apps/GameSaver/v2 或 D:\NAS\GameSaver"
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

          <BaiduOAuthFields v-if="driver === 'baidu'" v-model="baiduAuth" />
        </div>

        <div class="mt-4 flex flex-wrap items-center justify-between gap-3 border-t border-slate-800 pt-4">
          <label class="flex cursor-pointer items-center gap-2 text-xs text-slate-300">
            <input v-model="e2eEnabled" type="checkbox" class="h-4 w-4 accent-blue-500" />
            启用零知识端到端加密（可选：云端内容全密文，同步前需输入口令解锁）
          </label>

          <button
            type="button"
            :disabled="saving"
            class="rounded-lg bg-brand px-4 py-2 text-xs font-semibold text-white hover:bg-blue-500 disabled:opacity-50 cursor-pointer"
            @click="handleSaveRemote"
          >
            {{ saving ? "保存中..." : "保存远端配置" }}
          </button>
        </div>
      </div>
    </div>
  </section>
</template>
