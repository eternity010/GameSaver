mod fs_cache;
mod oauth;
mod transfer;

use fs_cache::BaiduFsIdCache;

pub use oauth::{
    build_baidu_authorize_url, exchange_baidu_oauth_code, refresh_baidu_oauth_token,
    BaiduOAuthToken, DEFAULT_BAIDU_OAUTH_BASE, DEFAULT_BAIDU_REDIRECT_URI,
};

use crate::error::SyncError;
use crate::storage::{
    normalize_rel_path, FileTransferOptions, RemoteCapabilities, RemoteEntry, RemoteStorage,
    TransferProgressFn, DEFAULT_TARGET_PACK_BYTES,
};
use async_trait::async_trait;
use bytes::Bytes;
use oauth::now_unix_sec;
use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Mutex, RwLock};

pub(super) const BAIDU_SLICE_BYTES: usize = 4 * 1024 * 1024;
const BAIDU_LIST_PAGE_LIMIT: usize = 1_000;
const BAIDU_LIST_MAX_OFFSET: usize = 100_000;
const BAIDU_ERR_NOT_FOUND: i64 = -9;
const BAIDU_ERR_FILE_NOT_EXIST: i64 = -7;
const BAIDU_ERR_TOKEN_EXPIRED: i64 = -6;
const BAIDU_ERR_BATCH_PARTIAL: i64 = 12;
const BAIDU_PCS_ERR_TOKEN_INVALID: i64 = 110;
const BAIDU_PCS_ERR_TOKEN_EXPIRED: i64 = 111;
const BAIDU_ERR_RATE_LIMIT: i64 = 31034;
const BAIDU_PCS_ERR_NOT_FOUND: i64 = 31066;
const BAIDU_PCS_ERR_IDC_ROUTING: i64 = -11015;

pub type BaiduTokenRefreshCallback = Arc<dyn Fn(BaiduOAuthToken) + Send + Sync>;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BaiduAdapterConfig {
    pub access_token: String,
    /// 网盘根目录（百度开放平台个人应用须位于 `/apps/<应用名>/...`，如 `/apps/GameSaver/v2`）
    pub remote_root: String,
    #[serde(default)]
    pub app_key: Option<String>,
    #[serde(default)]
    pub secret_key: Option<String>,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub expires_at_unix: Option<i64>,
    #[serde(default = "default_oauth_base")]
    pub oauth_api_base: String,
    #[serde(default = "default_pan_base")]
    pub pan_api_base: String,
    #[serde(default = "default_pcs_base")]
    pub pcs_api_base: String,
    #[serde(default = "default_retry_delays")]
    pub rate_limit_retry_ms: Vec<u64>,
}

impl Default for BaiduAdapterConfig {
    fn default() -> Self {
        Self {
            access_token: String::new(),
            remote_root: "/apps/GameSaver/v2".to_string(),
            app_key: None,
            secret_key: None,
            refresh_token: None,
            expires_at_unix: None,
            oauth_api_base: default_oauth_base(),
            pan_api_base: default_pan_base(),
            pcs_api_base: default_pcs_base(),
            rate_limit_retry_ms: default_retry_delays(),
        }
    }
}

fn default_oauth_base() -> String {
    DEFAULT_BAIDU_OAUTH_BASE.to_string()
}

fn default_pan_base() -> String {
    "https://pan.baidu.com".to_string()
}

fn default_pcs_base() -> String {
    "https://d.pcs.baidu.com".to_string()
}

fn default_retry_delays() -> Vec<u64> {
    vec![500, 1_000, 2_000, 4_000]
}

struct LiveTokenState {
    access_token: String,
    refresh_token: Option<String>,
    expires_at_unix: Option<i64>,
}

/// 百度网盘专用适配器：实现与 OpenDAL 完全相同的 `RemoteStorage` Trait。
/// - 4 MiB 磁盘流式分片 MD5 预创建 + superfile2 断点续传 + create 合并；
/// - 针对 HTTP 429 与 errno/error_code 31034 做指数退避重试；
/// - 若配置了 `app_key` + `secret_key` + `refresh_token`，遇到到期或 token 失效单飞自动续期并持久化回调；
/// - `supports_range_read = false`（上层自动走 Packfile 整包拉取缓存，极大幅降低请求数）。
pub struct BaiduNetdiskStorage {
    pub(super) client: Client,
    pub(super) cfg: BaiduAdapterConfig,
    token_state: RwLock<LiveTokenState>,
    refresh_lock: Mutex<()>,
    on_token_refreshed: Option<BaiduTokenRefreshCallback>,
    fs_cache: BaiduFsIdCache,
}

impl BaiduNetdiskStorage {
    pub fn new(cfg: BaiduAdapterConfig) -> Result<Self, SyncError> {
        let client = Client::builder()
            .user_agent("pan.baidu.com")
            .connect_timeout(Duration::from_secs(30))
            .read_timeout(Duration::from_secs(90))
            .build()
            .map_err(|e| SyncError::Storage(format!("初始化 HTTP 客户端失败：{e}")))?;
        let token_state = RwLock::new(LiveTokenState {
            access_token: cfg.access_token.clone(),
            refresh_token: cfg.refresh_token.clone(),
            expires_at_unix: cfg.expires_at_unix,
        });
        Ok(Self {
            client,
            cfg,
            token_state,
            refresh_lock: Mutex::new(()),
            on_token_refreshed: None,
            fs_cache: BaiduFsIdCache::new(),
        })
    }

    pub fn with_token_refresh_callback(mut self, cb: BaiduTokenRefreshCallback) -> Self {
        self.on_token_refreshed = Some(cb);
        self
    }

    pub(super) async fn current_access_token(&self) -> Result<String, SyncError> {
        let needs_proactive_refresh = {
            let guard = self.token_state.read().await;
            guard
                .expires_at_unix
                .map(|exp| now_unix_sec() + 300 >= exp)
                .unwrap_or(false)
                && guard.refresh_token.is_some()
        };
        if needs_proactive_refresh && self.try_refresh_token(None).await.is_ok() {
            return Ok(self.token_state.read().await.access_token.clone());
        }
        Ok(self.token_state.read().await.access_token.clone())
    }

    async fn try_refresh_token(&self, stale_access_token: Option<&str>) -> Result<String, SyncError> {
        let _singleflight = self.refresh_lock.lock().await;
        {
            let guard = self.token_state.read().await;
            if let Some(stale) = stale_access_token {
                if guard.access_token != stale {
                    return Ok(guard.access_token.clone());
                }
            } else if !guard
                .expires_at_unix
                .map(|exp| now_unix_sec() + 300 >= exp)
                .unwrap_or(false)
            {
                return Ok(guard.access_token.clone());
            }
        }

        let (app_key, secret_key) = match (self.cfg.app_key.as_deref(), self.cfg.secret_key.as_deref()) {
            (Some(ak), Some(sk)) if !ak.trim().is_empty() && !sk.trim().is_empty() => (ak, sk),
            _ => {
                return Err(SyncError::AuthFailed(
                    "百度网盘访问令牌已失效且未配置 AppKey/SecretKey 自动续期".into(),
                ));
            }
        };
        let refresh_tok = {
            let guard = self.token_state.read().await;
            guard.refresh_token.clone()
        }
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| SyncError::AuthFailed("百度网盘访问令牌已失效且缺少 refresh_token".into()))?;

        let refreshed = refresh_baidu_oauth_token(
            &self.cfg.oauth_api_base,
            app_key,
            secret_key,
            &refresh_tok,
        )
        .await?;

        let updated_snapshot = {
            let mut guard = self.token_state.write().await;
            guard.access_token = refreshed.access_token.clone();
            if refreshed.refresh_token.is_some() {
                guard.refresh_token = refreshed.refresh_token.clone();
            }
            guard.expires_at_unix = refreshed.expires_at_unix;
            BaiduOAuthToken {
                access_token: guard.access_token.clone(),
                refresh_token: guard.refresh_token.clone(),
                expires_in: refreshed.expires_in,
                expires_at_unix: guard.expires_at_unix,
            }
        };
        if let Some(cb) = &self.on_token_refreshed {
            cb(updated_snapshot);
        }
        Ok(refreshed.access_token)
    }

    pub(super) fn full_remote_path(&self, rel: &str) -> String {
        let root = self.cfg.remote_root.trim_end_matches('/');
        let norm = normalize_rel_path(rel);
        if norm.is_empty() {
            root.to_string()
        } else {
            format!("{root}/{norm}")
        }
    }

    fn strip_remote_root(&self, full: &str) -> String {
        let root = format!("{}/", self.cfg.remote_root.trim_end_matches('/'));
        full.strip_prefix(&root)
            .unwrap_or(full.trim_start_matches('/'))
            .to_string()
    }

    pub(super) async fn send_json_with_retry<F, Fut>(
        &self,
        mut make_req: F,
    ) -> Result<serde_json::Value, SyncError>
    where
        F: FnMut(String) -> Fut,
        Fut: std::future::Future<Output = Result<reqwest::Response, reqwest::Error>>,
    {
        let max_retries = self.cfg.rate_limit_retry_ms.len();
        let mut attempt = 0usize;
        let mut refreshed_once = false;

        loop {
            let token = self.current_access_token().await?;
            let resp = match make_req(token.clone()).await {
                Ok(r) => r,
                Err(_) if attempt < max_retries => {
                    tokio::time::sleep(Duration::from_millis(self.cfg.rate_limit_retry_ms[attempt])).await;
                    attempt += 1;
                    continue;
                }
                Err(e) => return Err(SyncError::Storage(format!("百度网盘请求失败：{e}"))),
            };
            let status = resp.status();
            if status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error() {
                if attempt < max_retries {
                    tokio::time::sleep(Duration::from_millis(self.cfg.rate_limit_retry_ms[attempt])).await;
                    attempt += 1;
                    continue;
                }
                return Err(if status == StatusCode::TOO_MANY_REQUESTS {
                    SyncError::RateLimited("HTTP 429 Too Many Requests".into())
                } else {
                    SyncError::Storage(format!("百度网盘服务端异常 HTTP {status}"))
                });
            }
            if status == StatusCode::UNAUTHORIZED {
                if !refreshed_once && self.try_refresh_token(Some(&token)).await.is_ok() {
                    refreshed_once = true;
                    continue;
                }
                return Err(SyncError::AuthFailed("HTTP 401 Unauthorized".into()));
            }

            let raw_body = resp
                .text()
                .await
                .map_err(|e| SyncError::Storage(format!("读取百度网盘响应失败 (HTTP {status})：{e}")))?;
            let val: serde_json::Value = serde_json::from_str(&raw_body).map_err(|e| {
                SyncError::Storage(format!("解析百度网盘响应失败 (HTTP {status})：{e}"))
            })?;
            let errno = val.get("errno").and_then(|v| v.as_i64());
            let pcs_code = val.get("error_code").and_then(|v| v.as_i64());
            let code = match (errno, pcs_code) {
                (Some(e), _) if e != 0 => e,
                (_, Some(c)) if c != 0 => c,
                _ => 0,
            };
            if code == 0 {
                if !status.is_success() {
                    return Err(SyncError::Storage(format!("百度网盘返回异常状态 HTTP {status}: {val}")));
                }
                return Ok(val);
            }
            if matches!(code, BAIDU_ERR_RATE_LIMIT | BAIDU_PCS_ERR_IDC_ROUTING) {
                if attempt < max_retries {
                    tokio::time::sleep(Duration::from_millis(self.cfg.rate_limit_retry_ms[attempt])).await;
                    attempt += 1;
                    continue;
                }
                return Err(if code == BAIDU_ERR_RATE_LIMIT {
                    SyncError::RateLimited(format!("百度网盘接口限流 (code={code})"))
                } else {
                    SyncError::Storage(format!("百度网盘节点路由异常 code={code} (HTTP {status}): {val}"))
                });
            }
            if matches!(
                code,
                BAIDU_ERR_TOKEN_EXPIRED | BAIDU_PCS_ERR_TOKEN_INVALID | BAIDU_PCS_ERR_TOKEN_EXPIRED
            ) {
                if !refreshed_once && self.try_refresh_token(Some(&token)).await.is_ok() {
                    refreshed_once = true;
                    continue;
                }
                return Err(SyncError::AuthFailed(format!(
                    "百度网盘访问令牌已失效 (code={code})"
                )));
            }
            if matches!(
                code,
                BAIDU_ERR_NOT_FOUND | BAIDU_ERR_FILE_NOT_EXIST | BAIDU_PCS_ERR_NOT_FOUND
            ) {
                return Err(SyncError::NotFound(format!("code={code}")));
            }
            if code == BAIDU_ERR_BATCH_PARTIAL {
                if let Some(info) = val.get("info").and_then(|v| v.as_array()) {
                    if !info.is_empty()
                        && info.iter().all(|item| {
                            matches!(
                                item.get("errno").and_then(|v| v.as_i64()),
                                Some(BAIDU_ERR_NOT_FOUND | BAIDU_ERR_FILE_NOT_EXIST)
                            )
                        })
                    {
                        return Err(SyncError::NotFound(format!("errno=12 all missing: {val}")));
                    }
                }
            }
            return Err(SyncError::Storage(format!(
                "百度网盘返回错误 code={code} (HTTP {status}): {val}"
            )));
        }
    }

    async fn list_dir_all(&self, dir_path: &str) -> Result<Vec<RemoteEntry>, SyncError> {
        let url = format!(
            "{}/rest/2.0/xpan/file",
            self.cfg.pan_api_base.trim_end_matches('/')
        );
        let limit_str = BAIDU_LIST_PAGE_LIMIT.to_string();
        let mut start = 0usize;
        let mut out = Vec::new();

        loop {
            let start_str = start.to_string();
            let res = self
                .send_json_with_retry(|token| {
                    self.client
                        .get(&url)
                        .query(&[
                            ("method", "list"),
                            ("access_token", token.as_str()),
                            ("dir", dir_path),
                            ("start", start_str.as_str()),
                            ("limit", limit_str.as_str()),
                        ])
                        .send()
                })
                .await;

            let val = match res {
                Ok(v) => v,
                Err(SyncError::NotFound(_)) => return Ok(out),
                Err(e) => return Err(e),
            };

            let Some(arr) = val.get("list").and_then(|v| v.as_array()) else {
                break;
            };
            let page_len = arr.len();
            let mut cache_batch = Vec::with_capacity(page_len);
            for item in arr {
                let full_path = item.get("path").and_then(|v| v.as_str()).unwrap_or("");
                let fs_id = item.get("fs_id").and_then(|v| v.as_u64()).unwrap_or(0);
                let is_dir = item.get("isdir").and_then(|v| v.as_i64()).unwrap_or(0) != 0;
                let size = item.get("size").and_then(|v| v.as_u64()).unwrap_or(0);
                let md5 = item.get("md5").and_then(|v| v.as_str()).map(ToString::to_string);
                let mtime = item.get("server_mtime").and_then(|v| v.as_i64());
                let entry = RemoteEntry {
                    path: self.strip_remote_root(full_path),
                    size,
                    etag: md5,
                    mtime_unix: mtime,
                    is_dir,
                };
                if !is_dir && fs_id != 0 && !full_path.is_empty() {
                    cache_batch.push((full_path.to_string(), fs_id, entry.clone()));
                }
                out.push(entry);
            }
            self.fs_cache.insert_batch(cache_batch).await;
            if page_len < BAIDU_LIST_PAGE_LIMIT || start.saturating_add(page_len) >= BAIDU_LIST_MAX_OFFSET {
                break;
            }
            start = start.saturating_add(page_len);
        }
        Ok(out)
    }

    pub(super) async fn resolve_fs_id(
        &self,
        rel_path: &str,
    ) -> Result<Option<(u64, RemoteEntry)>, SyncError> {
        let full = self.full_remote_path(rel_path);
        if let Some(hit) = self.fs_cache.get(&full).await {
            return Ok(Some(hit));
        }
        self.resolve_fs_id_uncached(rel_path).await
    }

    pub(super) async fn resolve_fs_id_uncached(
        &self,
        rel_path: &str,
    ) -> Result<Option<(u64, RemoteEntry)>, SyncError> {
        let full = self.full_remote_path(rel_path);
        let parent = full
            .rsplit_once('/')
            .map(|(p, _)| if p.is_empty() { "/" } else { p })
            .unwrap_or("/");
        let url = format!(
            "{}/rest/2.0/xpan/file",
            self.cfg.pan_api_base.trim_end_matches('/')
        );
        let limit_str = BAIDU_LIST_PAGE_LIMIT.to_string();
        let mut start = 0usize;

        loop {
            let start_str = start.to_string();
            let res = self
                .send_json_with_retry(|token| {
                    self.client
                        .get(&url)
                        .query(&[
                            ("method", "list"),
                            ("access_token", token.as_str()),
                            ("dir", parent),
                            ("start", start_str.as_str()),
                            ("limit", limit_str.as_str()),
                        ])
                        .send()
                })
                .await;

            let val = match res {
                Ok(v) => v,
                Err(SyncError::NotFound(_)) => return Ok(None),
                Err(e) => return Err(e),
            };

            let Some(arr) = val.get("list").and_then(|v| v.as_array()) else {
                return Ok(None);
            };
            let page_len = arr.len();
            let mut found = None;
            let mut cache_batch = Vec::with_capacity(page_len);
            for item in arr {
                let item_path = item.get("path").and_then(|v| v.as_str()).unwrap_or("");
                let fs_id = item.get("fs_id").and_then(|v| v.as_u64()).unwrap_or(0);
                let is_dir = item.get("isdir").and_then(|v| v.as_i64()).unwrap_or(0) != 0;
                let entry = RemoteEntry {
                    path: self.strip_remote_root(item_path),
                    size: item.get("size").and_then(|v| v.as_u64()).unwrap_or(0),
                    etag: item.get("md5").and_then(|v| v.as_str()).map(ToString::to_string),
                    mtime_unix: item.get("server_mtime").and_then(|v| v.as_i64()),
                    is_dir,
                };
                if !is_dir && fs_id != 0 && !item_path.is_empty() {
                    cache_batch.push((item_path.to_string(), fs_id, entry.clone()));
                }
                if item_path == full.as_str() {
                    found = Some((fs_id, entry));
                }
            }
            self.fs_cache.insert_batch(cache_batch).await;
            if found.is_some() {
                return Ok(found);
            }
            if page_len < BAIDU_LIST_PAGE_LIMIT || start.saturating_add(page_len) >= BAIDU_LIST_MAX_OFFSET {
                return Ok(None);
            }
            start = start.saturating_add(page_len);
        }
    }
}

#[async_trait]
impl RemoteStorage for BaiduNetdiskStorage {
    fn driver_name(&self) -> &'static str {
        "baidu"
    }

    fn capabilities(&self) -> RemoteCapabilities {
        RemoteCapabilities {
            supports_range_read: false,
            target_pack_bytes: DEFAULT_TARGET_PACK_BYTES,
            max_concurrency: 2,
            rate_limited: true,
        }
    }

    async fn list(&self, prefix: &str) -> Result<Vec<RemoteEntry>, SyncError> {
        let dir = self.full_remote_path(prefix);
        self.list_dir_all(&dir).await
    }

    async fn head(&self, path: &str) -> Result<Option<RemoteEntry>, SyncError> {
        Ok(self.resolve_fs_id(path).await?.map(|(_, entry)| entry))
    }

    async fn read(&self, path: &str) -> Result<Bytes, SyncError> {
        self.read_internal(path, None).await
    }

    async fn read_with_progress(
        &self,
        path: &str,
        on_progress: Option<TransferProgressFn>,
    ) -> Result<Bytes, SyncError> {
        self.read_internal(path, on_progress).await
    }

    async fn read_range(&self, _path: &str, _offset: u64, _len: u64) -> Result<Bytes, SyncError> {
        Err(SyncError::UnsupportedOperation(
            "百度网盘适配器采用整包 Packfile 缓存读取，不走碎片 Range 请求".to_string(),
        ))
    }

    async fn write(&self, path: &str, data: Bytes) -> Result<(), SyncError> {
        self.write_internal(path, data, None).await
    }

    async fn write_with_progress(
        &self,
        path: &str,
        data: Bytes,
        on_progress: Option<TransferProgressFn>,
    ) -> Result<(), SyncError> {
        self.write_internal(path, data, on_progress).await
    }

    async fn write_file(
        &self,
        remote_path: &str,
        local_path: &Path,
        opts: FileTransferOptions,
    ) -> Result<(), SyncError> {
        self.write_file_internal(remote_path, local_path, opts).await
    }

    async fn read_to_file(
        &self,
        remote_path: &str,
        local_path: &Path,
        opts: FileTransferOptions,
    ) -> Result<u64, SyncError> {
        self.read_to_file_internal(remote_path, local_path, opts)
            .await
    }

    async fn delete(&self, path: &str) -> Result<(), SyncError> {
        let full = self.full_remote_path(path);
        self.fs_cache.invalidate(&full).await;
        let url = format!(
            "{}/rest/2.0/xpan/file",
            self.cfg.pan_api_base.trim_end_matches('/')
        );
        let filelist =
            serde_json::to_string(&vec![full]).map_err(|e| SyncError::Codec(e.to_string()))?;
        match self
            .send_json_with_retry(|token| {
                self.client
                    .post(&url)
                    .query(&[
                        ("method", "filemanager"),
                        ("access_token", token.as_str()),
                        ("opera", "delete"),
                    ])
                    .form(&[("async", "0"), ("filelist", filelist.as_str())])
                    .send()
            })
            .await
        {
            Ok(_) | Err(SyncError::NotFound(_)) => Ok(()),
            Err(e) => Err(e),
        }
    }
}
