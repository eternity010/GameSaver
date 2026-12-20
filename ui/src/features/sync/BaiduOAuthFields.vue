<script setup lang="ts">
import { CheckCircle2, ChevronDown, ChevronRight, ExternalLink, Loader2 } from "lucide-vue-next";
import { ref } from "vue";
import { syncBaiduOAuthAuthorize, syncBaiduOAuthExchangeCode } from "../../api/commands";
import { useToastStore } from "../../stores/toast";
import { extractErrorMessage } from "../../utils/format";

export interface BaiduAuthState {
  appKey: string;
  secretKey: string;
  redirectUri: string;
  accessToken: string;
  refreshToken: string | null;
  expiresAtUnix: number | null;
}

const model = defineModel<BaiduAuthState>({ required: true });
const toast = useToastStore();

const authorizing = ref(false);
const exchanging = ref(false);
const showManualFallback = ref(false);
const manualCode = ref("");

async function handleOneClickAuthorize() {
  if (!model.value.appKey.trim() || !model.value.secretKey.trim()) {
    toast.push("请先填写百度开放平台的 AppKey 和 SecretKey", "warn");
    return;
  }
  authorizing.value = true;
  try {
    const tok = await syncBaiduOAuthAuthorize(
      model.value.appKey.trim(),
      model.value.secretKey.trim(),
      model.value.redirectUri.trim() || undefined,
    );
    model.value = {
      ...model.value,
      accessToken: tok.accessToken,
      refreshToken: tok.refreshToken,
      expiresAtUnix: tok.expiresAtUnix,
    };
    toast.push("百度网盘 OAuth 授权成功，已获取可自动续期令牌！", "success");
  } catch (err) {
    toast.push(`百度授权失败：${extractErrorMessage(err)}`, "error");
  } finally {
    authorizing.value = false;
  }
}

async function handleManualCodeExchange() {
  if (!model.value.appKey.trim() || !model.value.secretKey.trim() || !manualCode.value.trim()) {
    toast.push("请填写 AppKey、SecretKey 与授权 Code", "warn");
    return;
  }
  exchanging.value = true;
  try {
    const tok = await syncBaiduOAuthExchangeCode(
      model.value.appKey.trim(),
      model.value.secretKey.trim(),
      manualCode.value.trim(),
      model.value.redirectUri.trim() || "oob",
    );
    model.value = {
      ...model.value,
      accessToken: tok.accessToken,
      refreshToken: tok.refreshToken,
      expiresAtUnix: tok.expiresAtUnix,
    };
    manualCode.value = "";
    toast.push("授权码换取令牌成功！", "success");
  } catch (err) {
    toast.push(`授权码换取失败：${extractErrorMessage(err)}`, "error");
  } finally {
    exchanging.value = false;
  }
}
</script>

<template>
  <div class="space-y-3 md:col-span-2">
    <div class="rounded-lg border border-slate-800 bg-canvas/70 p-3.5 text-xs space-y-3">
      <div class="text-[11px] leading-relaxed text-slate-400">
        填写百度网盘开放平台「应用凭证」中的 <strong class="text-slate-200">AppKey</strong> 与
        <strong class="text-slate-200">SecretKey</strong>，回调地址保持与开放平台「安全设置」一致（默认
        <code class="text-slate-200">http://127.0.0.1:49173/baidu/oauth/callback</code>），网盘根目录须位于
        <code class="text-slate-200">/apps/&lt;应用名&gt;/...</code> 下。
      </div>

      <div class="grid grid-cols-1 gap-3 md:grid-cols-2">
        <label class="space-y-1">
          <span class="text-slate-400">AppKey</span>
          <input
            v-model="model.appKey"
            data-testid="baidu-app-key"
            type="text"
            placeholder="从百度开放平台复制 AppKey"
            class="w-full rounded-lg border border-slate-700 bg-surface px-3 py-2 font-mono text-white focus:border-brand focus:outline-none"
          />
        </label>

        <label class="space-y-1">
          <span class="text-slate-400">SecretKey</span>
          <input
            v-model="model.secretKey"
            data-testid="baidu-secret-key"
            type="password"
            placeholder="从百度开放平台复制 SecretKey"
            class="w-full rounded-lg border border-slate-700 bg-surface px-3 py-2 font-mono text-white focus:border-brand focus:outline-none"
          />
        </label>
      </div>

      <label class="block space-y-1">
        <span class="text-slate-400">OAuth 回调地址</span>
        <input
          v-model="model.redirectUri"
          data-testid="baidu-redirect-uri"
          type="text"
          placeholder="http://127.0.0.1:49173/baidu/oauth/callback"
          class="w-full rounded-lg border border-slate-700 bg-surface px-3 py-2 font-mono text-white focus:border-brand focus:outline-none"
        />
      </label>

      <div class="flex flex-wrap items-center justify-between gap-3 pt-1">
        <button
          type="button"
          :disabled="authorizing"
          data-testid="baidu-oauth-btn"
          class="inline-flex items-center gap-1.5 rounded-lg bg-live px-4 py-2 text-xs font-semibold text-slate-950 hover:bg-sky-300 disabled:opacity-50 cursor-pointer"
          @click="handleOneClickAuthorize"
        >
          <Loader2 v-if="authorizing" :size="14" class="animate-spin" />
          <ExternalLink v-else :size="14" />
          {{ authorizing ? "等待浏览器完成授权（最长 180 秒）..." : "一键打开浏览器授权百度网盘" }}
        </button>

        <span
          v-if="model.accessToken"
          data-testid="baidu-auth-ready"
          class="inline-flex items-center gap-1.5 rounded-full bg-guard/15 px-3 py-1 text-[11px] font-medium text-guard"
        >
          <CheckCircle2 :size="13" />
          {{ model.refreshToken ? "已授权（支持到期自动续期）" : "已填入 Access Token" }}
        </span>
      </div>

      <!-- 折叠高级兜底：oob 手动换码或直接填 Access Token -->
      <div class="border-t border-slate-800/80 pt-2">
        <button
          type="button"
          class="flex items-center gap-1 text-[11px] text-slate-400 hover:text-slate-200 cursor-pointer"
          @click="showManualFallback = !showManualFallback"
        >
          <ChevronDown v-if="showManualFallback" :size="13" />
          <ChevronRight v-else :size="13" />
          手动授权码 (oob) 换取 / 直接粘贴已有 Access Token
        </button>

        <div v-if="showManualFallback" class="mt-2.5 space-y-2.5">
          <div class="flex gap-2">
            <input
              v-model="manualCode"
              type="text"
              placeholder="粘贴百度返回的授权 Code"
              class="flex-1 rounded-lg border border-slate-700 bg-surface px-3 py-1.5 font-mono text-xs text-white focus:border-brand focus:outline-none"
            />
            <button
              type="button"
              :disabled="exchanging"
              class="rounded-lg border border-slate-600 bg-elevated px-3 py-1.5 text-xs text-slate-200 hover:bg-slate-700 disabled:opacity-50 cursor-pointer"
              @click="handleManualCodeExchange"
            >
              换取令牌
            </button>
          </div>
          <input
            v-model="model.accessToken"
            type="password"
            placeholder="或直接粘贴已有 OAuth Access Token"
            class="w-full rounded-lg border border-slate-700 bg-surface px-3 py-1.5 font-mono text-xs text-white focus:border-brand focus:outline-none"
          />
        </div>
      </div>
    </div>
  </div>
</template>
