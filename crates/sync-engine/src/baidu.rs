use crate::error::SyncError;
use crate::storage::{
    normalize_rel_path, RemoteCapabilities, RemoteEntry, RemoteStorage, TransferProgressFn,
    DEFAULT_TARGET_PACK_BYTES,
};
use async_trait::async_trait;
use bytes::Bytes;
use md5::{Digest, Md5};
use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::RwLock;

const BAIDU_SLICE_BYTES: usize = 4 * 1024 * 1024;
const BAIDU_ERR_NOT_FOUND: i64 = -9;
const BAIDU_ERR_FILE_NOT_EXIST: i64 = -7;
const BAIDU_ERR_TOKEN_EXPIRED: i64 = -6;
const BAIDU_ERR_RATE_LIMIT: i64 = 31034;

pub const DEFAULT_BAIDU_OAUTH_BASE: &str = "https://openapi.baidu.com/oauth/2.0";
pub const DEFAULT_BAIDU_REDIRECT_URI: &str = "http://127.0.0.1:49173/baidu/oauth/callback";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BaiduOAuthToken {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_in: Option<u64>,
    pub expires_at_unix: Option<i64>,
}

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

fn now_unix_sec() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// 生成百度网盘 OAuth 2.0 授权页 URL（支持本地回调地址或 `oob` 手动授权码）。
pub fn build_baidu_authorize_url(app_key: &str, redirect_uri: &str) -> Result<String, SyncError> {
    let app_key = app_key.trim();
    if app_key.is_empty() {
        return Err(SyncError::AuthFailed("百度 AppKey 不能为空".into()));
    }
    let redirect = redirect_uri.trim();
    let redirect = if redirect.is_empty() {
        DEFAULT_BAIDU_REDIRECT_URI
    } else {
        redirect
    };
    let mut url = reqwest::Url::parse(&format!("{DEFAULT_BAIDU_OAUTH_BASE}/authorize"))
        .map_err(|e| SyncError::AuthFailed(format!("构造百度授权地址失败：{e}")))?;
    url.query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", app_key)
        .append_pair("redirect_uri", redirect)
        .append_pair("scope", "basic,netdisk");
    Ok(url.into())
}

/// 使用百度 OAuth 授权码（Authorization Code）换取 `access_token` 与 `refresh_token`。
pub async fn exchange_baidu_oauth_code(
    oauth_base: &str,
    app_key: &str,
    secret_key: &str,
    code: &str,
    redirect_uri: &str,
) -> Result<BaiduOAuthToken, SyncError> {
    let app_key = app_key.trim();
    let secret_key = secret_key.trim();
    let code = code.trim();
    if app_key.is_empty() || secret_key.is_empty() {
        return Err(SyncError::AuthFailed("百度 AppKey 和 SecretKey 不能为空".into()));
    }
    if code.is_empty() {
        return Err(SyncError::AuthFailed("百度授权 Code 不能为空".into()));
    }
    let redirect = redirect_uri.trim();
    let redirect = if redirect.is_empty() {
        DEFAULT_BAIDU_REDIRECT_URI
    } else {
        redirect
    };

    let client = Client::builder()
        .user_agent("pan.baidu.com")
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| SyncError::AuthFailed(format!("初始化 HTTP 客户端失败：{e}")))?;

    let token_url = format!("{}/token", oauth_base.trim_end_matches('/'));
    let resp = client
        .get(&token_url)
        .query(&[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("client_id", app_key),
            ("client_secret", secret_key),
            ("redirect_uri", redirect),
        ])
        .send()
        .await
        .map_err(|e| SyncError::AuthFailed(format!("请求百度 OAuth Token 失败：{e}")))?;

    parse_oauth_token_response(resp).await
}

/// 使用 `refresh_token` 静默续期 `access_token`。
pub async fn refresh_baidu_oauth_token(
    oauth_base: &str,
    app_key: &str,
    secret_key: &str,
    refresh_token: &str,
) -> Result<BaiduOAuthToken, SyncError> {
    let client = Client::builder()
        .user_agent("pan.baidu.com")
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| SyncError::AuthFailed(format!("初始化 HTTP 客户端失败：{e}")))?;

    let token_url = format!("{}/token", oauth_base.trim_end_matches('/'));
    let resp = client
        .get(&token_url)
        .query(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token.trim()),
            ("client_id", app_key.trim()),
            ("client_secret", secret_key.trim()),
        ])
        .send()
        .await
        .map_err(|e| SyncError::AuthFailed(format!("续期百度 OAuth Token 失败：{e}")))?;

    parse_oauth_token_response(resp).await
}

async fn parse_oauth_token_response(resp: reqwest::Response) -> Result<BaiduOAuthToken, SyncError> {
    let status = resp.status();
    let val: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| SyncError::AuthFailed(format!("解析百度 OAuth 响应失败 (HTTP {status})：{e}")))?;

    if let Some(err) = val.get("error").and_then(|v| v.as_str()) {
        let desc = val
            .get("error_description")
            .and_then(|v| v.as_str())
            .unwrap_or("请检查 AppKey、SecretKey 与回调地址是否一致");
        return Err(SyncError::AuthFailed(format!("百度授权失败：{desc} ({err})")));
    }
    if !status.is_success() {
        return Err(SyncError::AuthFailed(format!("百度授权返回异常状态：HTTP {status}")));
    }

    let access_token = val
        .get("access_token")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| SyncError::AuthFailed("百度 OAuth 响应缺少 access_token".into()))?
        .to_string();
    let refresh_token = val
        .get("refresh_token")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let expires_in = val.get("expires_in").and_then(|v| v.as_u64());
    let expires_at_unix = expires_in.map(|sec| now_unix_sec().saturating_add(sec as i64));

    Ok(BaiduOAuthToken {
        access_token,
        refresh_token,
        expires_in,
        expires_at_unix,
    })
}

struct LiveTokenState {
    access_token: String,
    refresh_token: Option<String>,
    expires_at_unix: Option<i64>,
}

/// 百度网盘专用适配器：实现与 OpenDAL 完全相同的 `RemoteStorage` Trait。
/// - 4 MiB 分片 MD5 预创建 + superfile2 上传 + create 合并；
/// - 针对 HTTP 429 与 errno 31034 做指数退避重试；
/// - 若配置了 `app_key` + `secret_key` + `refresh_token`，遇到到期或 `errno=-6` 自动续期重试；
/// - `supports_range_read = false`（上层自动走 Packfile 整包拉取缓存，极大幅降低请求数）。
pub struct BaiduNetdiskStorage {
    client: Client,
    cfg: BaiduAdapterConfig,
    token_state: RwLock<LiveTokenState>,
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
        })
    }

    async fn current_access_token(&self) -> Result<String, SyncError> {
        let needs_proactive_refresh = {
            let guard = self.token_state.read().await;
            guard
                .expires_at_unix
                .map(|exp| now_unix_sec() + 300 >= exp)
                .unwrap_or(false)
                && guard.refresh_token.is_some()
        };
        if needs_proactive_refresh && self.try_refresh_token().await.is_ok() {
            return Ok(self.token_state.read().await.access_token.clone());
        }
        Ok(self.token_state.read().await.access_token.clone())
    }

    async fn try_refresh_token(&self) -> Result<String, SyncError> {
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

        let mut guard = self.token_state.write().await;
        guard.access_token = refreshed.access_token.clone();
        if refreshed.refresh_token.is_some() {
            guard.refresh_token = refreshed.refresh_token;
        }
        guard.expires_at_unix = refreshed.expires_at_unix;
        Ok(refreshed.access_token)
    }

    fn full_remote_path(&self, rel: &str) -> String {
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

    async fn send_json_with_retry<F, Fut>(&self, mut make_req: F) -> Result<serde_json::Value, SyncError>
    where
        F: FnMut(String) -> Fut,
        Fut: std::future::Future<Output = Result<reqwest::Response, reqwest::Error>>,
    {
        let max_retries = self.cfg.rate_limit_retry_ms.len();
        let mut attempt = 0usize;
        let mut refreshed_once = false;

        loop {
            let token = self.current_access_token().await?;
            let resp = make_req(token)
                .await
                .map_err(|e| SyncError::Storage(format!("百度网盘请求失败：{e}")))?;
            let status = resp.status();
            if status == StatusCode::TOO_MANY_REQUESTS {
                if attempt < max_retries {
                    let delay = self.cfg.rate_limit_retry_ms[attempt];
                    attempt += 1;
                    tokio::time::sleep(Duration::from_millis(delay)).await;
                    continue;
                }
                return Err(SyncError::RateLimited("HTTP 429 Too Many Requests".into()));
            }
            if status == StatusCode::UNAUTHORIZED {
                if !refreshed_once && self.try_refresh_token().await.is_ok() {
                    refreshed_once = true;
                    continue;
                }
                return Err(SyncError::AuthFailed("HTTP 401 Unauthorized".into()));
            }

            let val: serde_json::Value = resp
                .json()
                .await
                .map_err(|e| SyncError::Storage(format!("解析百度网盘响应失败：{e}")))?;
            let errno = val.get("errno").and_then(|v| v.as_i64()).unwrap_or(0);
            if errno == 0 {
                return Ok(val);
            }
            if errno == BAIDU_ERR_RATE_LIMIT {
                if attempt < max_retries {
                    let delay = self.cfg.rate_limit_retry_ms[attempt];
                    attempt += 1;
                    tokio::time::sleep(Duration::from_millis(delay)).await;
                    continue;
                }
                return Err(SyncError::RateLimited("百度网盘接口限流 (errno=31034)".into()));
            }
            if errno == BAIDU_ERR_TOKEN_EXPIRED {
                if !refreshed_once && self.try_refresh_token().await.is_ok() {
                    refreshed_once = true;
                    continue;
                }
                return Err(SyncError::AuthFailed("百度网盘访问令牌已失效 (errno=-6)".into()));
            }
            if errno == BAIDU_ERR_NOT_FOUND || errno == BAIDU_ERR_FILE_NOT_EXIST {
                return Err(SyncError::NotFound(format!("errno={errno}")));
            }
            return Err(SyncError::Storage(format!(
                "百度网盘返回错误 errno={errno}: {val}"
            )));
        }
    }

    async fn list_dir_once(&self, dir_path: &str) -> Result<Vec<RemoteEntry>, SyncError> {
        let url = format!("{}/rest/2.0/xpan/file", self.cfg.pan_api_base.trim_end_matches('/'));
        let res = self
            .send_json_with_retry(|token| {
                self.client
                    .get(&url)
                    .query(&[
                        ("method", "list"),
                        ("access_token", token.as_str()),
                        ("dir", dir_path),
                        ("limit", "1000"),
                    ])
                    .send()
            })
            .await;

        let val = match res {
            Ok(v) => v,
            Err(SyncError::NotFound(_)) => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };

        let mut out = Vec::new();
        if let Some(arr) = val.get("list").and_then(|v| v.as_array()) {
            for item in arr {
                let full_path = item.get("path").and_then(|v| v.as_str()).unwrap_or("");
                let is_dir = item.get("isdir").and_then(|v| v.as_i64()).unwrap_or(0) != 0;
                let size = item.get("size").and_then(|v| v.as_u64()).unwrap_or(0);
                let md5 = item.get("md5").and_then(|v| v.as_str()).map(ToString::to_string);
                let mtime = item.get("server_mtime").and_then(|v| v.as_i64());
                out.push(RemoteEntry {
                    path: self.strip_remote_root(full_path),
                    size,
                    etag: md5,
                    mtime_unix: mtime,
                    is_dir,
                });
            }
        }
        Ok(out)
    }

    async fn resolve_fs_id(&self, rel_path: &str) -> Result<Option<(u64, RemoteEntry)>, SyncError> {
        let full = self.full_remote_path(rel_path);
        let parent = full
            .rsplit_once('/')
            .map(|(p, _)| if p.is_empty() { "/" } else { p })
            .unwrap_or("/");
        let url = format!("{}/rest/2.0/xpan/file", self.cfg.pan_api_base.trim_end_matches('/'));
        let res = self
            .send_json_with_retry(|token| {
                self.client
                    .get(&url)
                    .query(&[
                        ("method", "list"),
                        ("access_token", token.as_str()),
                        ("dir", parent),
                        ("limit", "1000"),
                    ])
                    .send()
            })
            .await;

        let val = match res {
            Ok(v) => v,
            Err(SyncError::NotFound(_)) => return Ok(None),
            Err(e) => return Err(e),
        };

        if let Some(arr) = val.get("list").and_then(|v| v.as_array()) {
            for item in arr {
                if item.get("path").and_then(|v| v.as_str()) == Some(full.as_str()) {
                    let fs_id = item.get("fs_id").and_then(|v| v.as_u64()).unwrap_or(0);
                    let entry = RemoteEntry {
                        path: self.strip_remote_root(&full),
                        size: item.get("size").and_then(|v| v.as_u64()).unwrap_or(0),
                        etag: item.get("md5").and_then(|v| v.as_str()).map(ToString::to_string),
                        mtime_unix: item.get("server_mtime").and_then(|v| v.as_i64()),
                        is_dir: item.get("isdir").and_then(|v| v.as_i64()).unwrap_or(0) != 0,
                    };
                    return Ok(Some((fs_id, entry)));
                }
            }
        }
        Ok(None)
    }
    async fn read_internal(
        &self,
        path: &str,
        on_progress: Option<TransferProgressFn>,
    ) -> Result<Bytes, SyncError> {
        let (fs_id, _) = self
            .resolve_fs_id(path)
            .await?
            .ok_or_else(|| SyncError::NotFound(path.to_string()))?;

        let metas_url = format!(
            "{}/rest/2.0/xpan/multimedia",
            self.cfg.pan_api_base.trim_end_matches('/')
        );
        let fsids_param = format!("[{fs_id}]");
        let meta = self
            .send_json_with_retry(|token| {
                self.client
                    .get(&metas_url)
                    .query(&[
                        ("method", "filemetas"),
                        ("access_token", token.as_str()),
                        ("fsids", fsids_param.as_str()),
                        ("dlink", "1"),
                    ])
                    .send()
            })
            .await?;

        let dlink = meta
            .get("list")
            .and_then(|v| v.as_array())
            .and_then(|arr| arr.first())
            .and_then(|item| item.get("dlink"))
            .and_then(|v| v.as_str())
            .ok_or_else(|| SyncError::Storage("filemetas 未返回 dlink".into()))?;

        let expected_size = meta
            .get("list")
            .and_then(|v| v.as_array())
            .and_then(|arr| arr.first())
            .and_then(|item| item.get("size"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0);

        let token = self.current_access_token().await?;
        let sep = if dlink.contains('?') { '&' } else { '?' };
        let dl_url = format!("{dlink}{sep}access_token={token}");
        let mut resp = self
            .client
            .get(&dl_url)
            .send()
            .await
            .map_err(|e| SyncError::Storage(format!("下载 dlink 失败：{e}")))?;
        if !resp.status().is_success() {
            return Err(SyncError::Storage(format!(
                "下载 dlink 返回状态 {}",
                resp.status()
            )));
        }
        let total_bytes = resp.content_length().unwrap_or(expected_size);
        let mut buf = Vec::with_capacity(total_bytes.min(64 * 1024 * 1024) as usize);
        if let Some(cb) = &on_progress {
            cb(0, total_bytes);
        }
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| SyncError::Storage(format!("读取下载流失败：{e}")))?
        {
            buf.extend_from_slice(&chunk);
            if let Some(cb) = &on_progress {
                let done = buf.len() as u64;
                cb(done, total_bytes.max(done));
            }
        }
        Ok(Bytes::from(buf))
    }

    async fn write_internal(
        &self,
        path: &str,
        data: Bytes,
        on_progress: Option<TransferProgressFn>,
    ) -> Result<(), SyncError> {
        let full = self.full_remote_path(path);
        let total_bytes = data.len() as u64;
        if let Some(cb) = &on_progress {
            cb(0, total_bytes);
        }
        let slices: Vec<&[u8]> = if data.is_empty() {
            vec![&[]]
        } else {
            data.chunks(BAIDU_SLICE_BYTES).collect()
        };
        let block_md5s: Vec<String> = slices.iter().map(|s| md5_hex(s)).collect();
        let block_list_json =
            serde_json::to_string(&block_md5s).map_err(|e| SyncError::Codec(e.to_string()))?;

        // 1. precreate
        let pre_url = format!(
            "{}/rest/2.0/xpan/file",
            self.cfg.pan_api_base.trim_end_matches('/')
        );
        let size_str = data.len().to_string();
        let pre = self
            .send_json_with_retry(|token| {
                self.client
                    .post(&pre_url)
                    .query(&[
                        ("method", "precreate"),
                        ("access_token", token.as_str()),
                    ])
                    .form(&[
                        ("path", full.as_str()),
                        ("size", size_str.as_str()),
                        ("isdir", "0"),
                        ("autoinit", "1"),
                        ("rtype", "3"), // 覆盖同名文件（幂等写语义）
                        ("block_list", block_list_json.as_str()),
                    ])
                    .send()
            })
            .await?;

        let uploadid = pre
            .get("uploadid")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let return_type = pre.get("return_type").and_then(|v| v.as_i64()).unwrap_or(1);

        // return_type == 2 表示超秒传已直接命中，无需分片上传
        if return_type == 2 {
            if let Some(cb) = &on_progress {
                cb(total_bytes, total_bytes);
            }
            return Ok(());
        }

        let pcs_url = format!(
            "{}/rest/2.0/pcs/superfile2",
            self.cfg.pcs_api_base.trim_end_matches('/')
        );
        let mut uploaded_bytes: u64 = 0;
        for (partseq, slice) in slices.iter().enumerate() {
            let seq_str = partseq.to_string();
            let payload = slice.to_vec();
            self.send_json_with_retry(|token| {
                let part = reqwest::multipart::Part::bytes(payload.clone()).file_name("chunk");
                let form = reqwest::multipart::Form::new().part("file", part);
                self.client
                    .post(&pcs_url)
                    .query(&[
                        ("method", "upload"),
                        ("access_token", token.as_str()),
                        ("type", "tmpfile"),
                        ("path", full.as_str()),
                        ("uploadid", uploadid.as_str()),
                        ("partseq", seq_str.as_str()),
                    ])
                    .multipart(form)
                    .send()
            })
            .await?;
            uploaded_bytes = uploaded_bytes.saturating_add(slice.len() as u64);
            if let Some(cb) = &on_progress {
                cb(uploaded_bytes.min(total_bytes), total_bytes);
            }
        }

        // 3. create 合并生效
        self.send_json_with_retry(|token| {
            self.client
                .post(&pre_url)
                .query(&[
                    ("method", "create"),
                    ("access_token", token.as_str()),
                ])
                .form(&[
                    ("path", full.as_str()),
                    ("size", size_str.as_str()),
                    ("isdir", "0"),
                    ("rtype", "3"),
                    ("uploadid", uploadid.as_str()),
                    ("block_list", block_list_json.as_str()),
                ])
                .send()
        })
        .await?;

        if let Some(cb) = &on_progress {
            cb(total_bytes, total_bytes);
        }
        Ok(())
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
        self.list_dir_once(&dir).await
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

    async fn delete(&self, path: &str) -> Result<(), SyncError> {
        let full = self.full_remote_path(path);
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

fn md5_hex(bytes: &[u8]) -> String {
    let mut hasher = Md5::new();
    hasher.update(bytes);
    crate::crypto::hex_encode(&hasher.finalize())
}
