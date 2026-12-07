use reqwest::blocking::Response;
use reqwest::blocking::{multipart, Client};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashSet, VecDeque},
    fs,
    io::{BufWriter, Cursor, Read, Seek, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        Arc, Condvar, Mutex, OnceLock,
    },
    time::{Duration, Instant},
};

use super::baidu_auth_service::configuration_id;
use crate::repositories::baidu_token_repository::BaiduAuthorization;
pub use crate::repositories::baidu_token_repository::BaiduToken;
use crate::repositories::baidu_token_repository::{BaiduTokenRepository, AUTHORIZATION_CHANGED};
use uuid::Uuid;

const API_BASE: &str = "https://pan.baidu.com";
pub(crate) const REMOTE_GAMES_ROOT: &str = "/apps/GameSaver/games";
const UPLOAD_API_BASE: &str = "https://d.pcs.baidu.com";
const CHUNK_SIZE: u64 = 4 * 1024 * 1024;
const UPLOAD_CONCURRENCY: usize = 3;
const MAX_REQUEST_ATTEMPTS: usize = 3;
const SLOW_CHUNK_MIN_BYTES: usize = 1024 * 1024;
const SLOW_CHUNK_SPEED_THRESHOLD_BPS: f64 = 256.0 * 1024.0;
const SLOW_CHUNKS_BEFORE_SWITCH: usize = 2;
const HOST_SWITCH_COOLDOWN: Duration = Duration::from_secs(10);
const UPLOAD_PROGRESS_TICK: Duration = Duration::from_millis(800);
const UPLOAD_SPEED_WINDOW: Duration = Duration::from_secs(4);
const TOKEN_REFRESH_LEEWAY_MS: u64 = 5 * 60 * 1000;
const OAUTH_TOKEN_URL: &str = "https://openapi.baidu.com/oauth/2.0/token";

static TOKEN_REFRESH_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BaiduConnectionStatus {
    pub authorized: bool,
    pub token_path: Option<String>,
    pub expires_at: Option<u64>,
    pub expired: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refresh_error: Option<String>,
    pub reauthorization_required: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteFile {
    pub path: String,
    pub fs_id: u64,
    pub size: u64,
    pub md5: Option<String>,
    pub is_dir: bool,
    pub server_mtime: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct RemoteFilePage {
    pub files: Vec<RemoteFile>,
    pub has_more: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BaiduQuota {
    pub total: u64,
    pub used: u64,
    pub free: u64,
    pub expires_soon: bool,
}

#[derive(Debug, Deserialize)]
struct PrecreateResponse {
    uploadid: Option<String>,
}

#[derive(Debug, Deserialize)]
struct LocateResponse {
    servers: Option<Vec<UploadServer>>,
    bak_servers: Option<Vec<UploadServer>>,
    host: Option<String>,
}

#[derive(Debug, Deserialize)]
struct UploadServer {
    server: Option<String>,
}

#[derive(Debug, Deserialize)]
struct FileListResponse {
    list: Option<Vec<FileListItem>>,
    has_more: Option<u8>,
}

#[derive(Debug, Deserialize)]
struct FileListItem {
    #[serde(default)]
    path: String,
    #[serde(default)]
    fs_id: u64,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    md5: Option<String>,
    #[serde(default)]
    isdir: u8,
    #[serde(default)]
    server_mtime: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct CreatedFileResponse {
    #[serde(default)]
    fs_id: u64,
    #[serde(default)]
    md5: Option<String>,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    server_mtime: Option<u64>,
    #[serde(default)]
    mtime: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct QuotaResponse {
    #[serde(default)]
    total: u64,
    #[serde(default)]
    used: u64,
    #[serde(default)]
    free: u64,
    #[serde(default)]
    expire: bool,
}

#[derive(Debug, Deserialize)]
struct MetaResponse {
    list: Option<Vec<MetaItem>>,
}

#[derive(Debug, Deserialize)]
struct MetaItem {
    dlink: Option<String>,
}

#[derive(Debug, Deserialize)]
struct OAuthTokenResponse {
    access_token: Option<String>,
    refresh_token: Option<String>,
    expires_in: Option<u64>,
    error: Option<String>,
    error_description: Option<String>,
}

/// 在 access token 失效时重新走 OAuth 刷新所需的凭据。
///
/// 故意不实现 `Debug`，避免 AppKey/SecretKey 被格式化进日志或错误信息。
#[derive(Clone)]
struct RefreshContext {
    app_key: String,
    secret_key: String,
}

#[derive(Debug, Clone)]
pub struct BaiduEndpoints {
    pub api_base: String,
    pub upload_api_base: String,
    pub oauth_token_url: String,
}

impl Default for BaiduEndpoints {
    fn default() -> Self {
        Self {
            api_base: API_BASE.to_string(),
            upload_api_base: UPLOAD_API_BASE.to_string(),
            oauth_token_url: OAUTH_TOKEN_URL.to_string(),
        }
    }
}

impl BaiduEndpoints {
    pub fn from_single_base(base_url: impl AsRef<str>) -> Self {
        let base = base_url.as_ref().trim_end_matches('/');
        Self {
            api_base: base.to_string(),
            upload_api_base: base.to_string(),
            oauth_token_url: format!("{base}/oauth/2.0/token"),
        }
    }
}

pub struct BaiduNetdiskClient {
    client: Client,
    /// access token 可在运行期刷新，因此用 `Mutex` 包裹以支持 `&self` 访问。
    token: Mutex<BaiduToken>,
    app_data_dir: PathBuf,
    refresh_context: Option<RefreshContext>,
    authorization_revision: Option<String>,
    configuration_id: Option<String>,
    endpoints: BaiduEndpoints,
}

impl BaiduNetdiskClient {
    pub(crate) fn load_configured(app_data_dir: &Path) -> Result<Self, String> {
        Self::load_configured_with_endpoints(app_data_dir, BaiduEndpoints::default())
    }

    pub fn load_configured_with_endpoints(
        app_data_dir: &Path,
        endpoints: BaiduEndpoints,
    ) -> Result<Self, String> {
        match crate::repositories::BaiduConfigRepository::load(app_data_dir)? {
            Some(config) => Self::load_from_app_data_with_credentials_and_endpoints(
                app_data_dir,
                Some(&config.app_key),
                Some(&config.secret_key),
                endpoints,
            ),
            None => Err("请先在平台设置中配置百度 AppKey 和 SecretKey".into()),
        }
    }

    pub fn store_configured_token(app_data_dir: &Path, token: BaiduToken) -> Result<(), String> {
        let config = crate::repositories::BaiduConfigRepository::load(app_data_dir)?
            .ok_or_else(|| "请先在平台设置中配置百度 AppKey 和 SecretKey".to_string())?;
        let config_id = Some(configuration_id(&config.app_key, &config.secret_key));
        BaiduTokenRepository::update(app_data_dir, |_| {
            Ok(BaiduAuthorization::new(Some(token), config_id))
        })
        .map(|_| ())
    }

    /// 纯本地读取当前已授权百度账号的缓存作用域标识（不发起网络请求或 Token 刷新）。
    /// 用于商店磁盘快照校验，确保切换账号或凭证后绝不命中旧账号快照。
    pub(crate) fn local_store_cache_scope(app_data_dir: &Path) -> Option<String> {
        let config = crate::repositories::BaiduConfigRepository::load(app_data_dir).ok()??;
        let app_key = config.app_key.trim();
        let secret_key = config.secret_key.trim();
        if app_key.is_empty() || secret_key.is_empty() {
            return None;
        }
        let config_id = Some(configuration_id(app_key, secret_key));
        let authorization =
            BaiduTokenRepository::load(app_data_dir, config_id.as_deref()).ok()??;
        if authorization.configuration_id != config_id || authorization.token.is_none() {
            return None;
        }
        Some(authorization.revision)
    }

    pub fn remote_body_dir(game_key: &str) -> Result<String, String> {
        if !crate::domain::is_safe_path_segment(game_key) {
            return Err("gameKey 包含不支持的远程路径字符".into());
        }
        Ok(format!("{REMOTE_GAMES_ROOT}/{}/body", game_key.trim()))
    }

    #[cfg(test)]
    fn load_from_app_data(app_data_dir: &Path) -> Result<Self, String> {
        Self::load_from_app_data_with_credentials_and_endpoints(
            app_data_dir,
            None,
            None,
            BaiduEndpoints::default(),
        )
    }

    fn load_from_app_data_with_credentials_and_endpoints(
        app_data_dir: &Path,
        app_key: Option<&str>,
        secret_key: Option<&str>,
        endpoints: BaiduEndpoints,
    ) -> Result<Self, String> {
        let refresh_context = match (app_key, secret_key) {
            (Some(app_key), Some(secret_key))
                if !app_key.trim().is_empty() && !secret_key.trim().is_empty() =>
            {
                Some(RefreshContext {
                    app_key: app_key.to_string(),
                    secret_key: secret_key.to_string(),
                })
            }
            _ => None,
        };
        let config_id = refresh_context
            .as_ref()
            .map(|context| configuration_id(&context.app_key, &context.secret_key));
        let authorization = BaiduTokenRepository::load(app_data_dir, config_id.as_deref())?
            .ok_or_else(|| "未找到百度网盘授权信息，请先完成百度网盘授权".to_string())?;
        if authorization.configuration_id != config_id && authorization.token.is_some() {
            return Err("百度应用凭证已变更，请重新授权".into());
        }
        let token = authorization
            .token
            .ok_or_else(|| "百度网盘尚未授权或授权已失效，请重新授权".to_string())?;
        let mut client =
            Self::from_parts(token, app_data_dir.to_path_buf(), refresh_context, endpoints)?;
        client.authorization_revision = Some(authorization.revision);
        client.configuration_id = config_id;
        if !client.token_is_stale() || client.refresh_token(None)? {
            return Ok(client);
        }
        // 没有刷新凭据，且磁盘上也没有更新的授权：只有在已完全过期时才报错，
        // 距离过期尚有时间时保持原来的「可用」判断。
        if client.access_token_expired() {
            return Err("百度网盘授权已过期，请先配置 AppKey 和 SecretKey 后重新授权".to_string());
        }
        Ok(client)
    }

    pub fn connection_status(app_data_dir: &Path) -> BaiduConnectionStatus {
        let mut status = BaiduConnectionStatus {
            authorized: false,
            token_path: None,
            expires_at: None,
            expired: false,
            refresh_error: None,
            reauthorization_required: false,
        };
        let result = (|| -> Result<(), String> {
            let config = crate::repositories::BaiduConfigRepository::load(app_data_dir)?;
            let config_id = config
                .as_ref()
                .map(|value| configuration_id(&value.app_key, &value.secret_key));
            let Some(authorization) =
                BaiduTokenRepository::load(app_data_dir, config_id.as_deref())?
            else {
                return Ok(());
            };
            status.token_path = Some(
                BaiduTokenRepository::path(app_data_dir)
                    .to_string_lossy()
                    .into_owned(),
            );
            let Some(token) = authorization.token else {
                return Ok(());
            };
            if authorization.configuration_id != config_id || config.is_none() {
                return Err("百度应用凭证已变更或缺失，请配置后重新授权".into());
            }
            status.authorized = true;
            status.expires_at = token.expires_at;
            status.expired = token.expires_at.is_some_and(|value| value <= now_millis());
            let client = Self::load_configured(app_data_dir)?;
            let token = client
                .token
                .lock()
                .map_err(|_| "读取百度授权状态失败".to_string())?;
            status.expires_at = token.expires_at;
            status.expired = token.expires_at.is_some_and(|value| value <= now_millis());
            Ok(())
        })();
        if let Err(error) = result {
            status.reauthorization_required = authorization_required(&error);
            status.refresh_error = Some(error);
        }
        status
    }

    #[cfg(test)]
    fn save_token(app_data_dir: &Path, token: BaiduToken) -> Result<(), String> {
        BaiduTokenRepository::update(app_data_dir, |_| {
            Ok(BaiduAuthorization::new(Some(token), None))
        })
        .map(|_| ())
    }

    /// 仅用于单元测试：构造一个不具备刷新能力、不落盘的客户端。
    #[cfg(test)]
    pub fn new(token: BaiduToken) -> Result<Self, String> {
        Self::from_parts(token, PathBuf::new(), None, BaiduEndpoints::default())
    }

    /// 构造指向自定义端点（如集成测试本地 Mock 服务）的客户端。
    pub fn with_endpoints(
        token: BaiduToken,
        app_data_dir: PathBuf,
        endpoints: BaiduEndpoints,
    ) -> Result<Self, String> {
        Self::from_parts(token, app_data_dir, None, endpoints)
    }

    fn from_parts(
        token: BaiduToken,
        app_data_dir: PathBuf,
        refresh_context: Option<RefreshContext>,
        endpoints: BaiduEndpoints,
    ) -> Result<Self, String> {
        if token.access_token.trim().is_empty() {
            return Err("百度网盘授权信息缺少 access token".to_string());
        }
        let client = Client::builder()
            .no_proxy()
            .connect_timeout(Duration::from_secs(20))
            .timeout(Duration::from_secs(120))
            .user_agent("pan.baidu.com")
            .build()
            .map_err(|err| format!("创建百度网盘网络客户端失败：{err}"))?;
        Ok(Self {
            client,
            token: Mutex::new(token),
            app_data_dir,
            refresh_context,
            authorization_revision: None,
            configuration_id: None,
            endpoints,
        })
    }

    fn access_token(&self) -> Result<String, String> {
        self.synchronize_authorization()?;
        Ok(self
            .token
            .lock()
            .map_err(|_| "百度网盘授权状态不可用".to_string())?
            .access_token
            .clone())
    }

    /// access token 是否已进入刷新窗口（距过期不足 5 分钟）或已过期。
    fn token_is_stale(&self) -> bool {
        self.token
            .lock()
            .map(|token| token_needs_refresh(token.expires_at))
            .unwrap_or(true)
    }

    fn access_token_expired(&self) -> bool {
        self.token
            .lock()
            .map(|token| {
                token
                    .expires_at
                    .is_some_and(|expires_at| expires_at <= now_millis())
            })
            .unwrap_or(true)
    }

    fn store_token(&self, token: BaiduToken) -> Result<(), String> {
        *self
            .token
            .lock()
            .map_err(|_| "百度网盘授权状态不可用".to_string())? = token;
        Ok(())
    }

    pub(crate) fn store_cache_scope(&self) -> Result<&str, String> {
        self.synchronize_authorization()?;
        self.authorization_revision
            .as_deref()
            .ok_or_else(|| AUTHORIZATION_CHANGED.to_string())
    }

    pub fn app_data_dir(&self) -> &Path {
        &self.app_data_dir
    }

    fn synchronize_authorization(&self) -> Result<(), String> {
        let Some(revision) = self.authorization_revision.as_deref() else {
            return Ok(());
        };
        let authorization =
            BaiduTokenRepository::load(&self.app_data_dir, self.configuration_id.as_deref())?
                .ok_or_else(|| AUTHORIZATION_CHANGED.to_string())?;
        if authorization.revision != revision
            || authorization.configuration_id != self.configuration_id
        {
            return Err(AUTHORIZATION_CHANGED.into());
        }
        let token = authorization
            .token
            .ok_or_else(|| AUTHORIZATION_CHANGED.to_string())?;
        self.store_token(token)
    }

    fn refresh_token(&self, rejected_token: Option<&str>) -> Result<bool, String> {
        self.refresh_token_with(rejected_token, |context| {
            self.fetch_refreshed_token(context)
        })
    }

    fn refresh_token_with(
        &self,
        rejected_token: Option<&str>,
        fetch: impl FnOnce(&RefreshContext) -> Result<BaiduToken, String>,
    ) -> Result<bool, String> {
        let lock = TOKEN_REFRESH_LOCK.get_or_init(|| Mutex::new(()));
        let _guard = lock
            .lock()
            .map_err(|_| "百度网盘 Token 刷新锁不可用".to_string())?;

        let current = self.access_token()?;
        if rejected_token.is_some_and(|rejected| rejected != current)
            && !self.access_token_expired()
        {
            return Ok(true);
        }
        if rejected_token.is_none() && !self.token_is_stale() {
            return Ok(true);
        }
        let Some(context) = self.refresh_context.clone() else {
            return Ok(false);
        };
        let token = fetch(&context)?;
        if token.access_token.trim().is_empty()
            || token
                .expires_at
                .is_some_and(|expires| expires <= now_millis())
        {
            return Err("百度 Token 刷新结果无效，请重新授权".into());
        }
        self.commit_refreshed_token(&current, token)?;
        Ok(true)
    }

    fn commit_refreshed_token(
        &self,
        previous_access_token: &str,
        token: BaiduToken,
    ) -> Result<(), String> {
        if let Some(revision) = self.authorization_revision.as_deref() {
            BaiduTokenRepository::update(&self.app_data_dir, |current| {
                let mut current = current.ok_or_else(|| AUTHORIZATION_CHANGED.to_string())?;
                if current.revision != revision
                    || current.configuration_id != self.configuration_id
                    || current
                        .token
                        .as_ref()
                        .is_none_or(|old| old.access_token != previous_access_token)
                {
                    return Err(AUTHORIZATION_CHANGED.into());
                }
                current.token = Some(token.clone());
                Ok(current)
            })?;
        }
        self.store_token(token)
    }

    fn fetch_refreshed_token(&self, context: &RefreshContext) -> Result<BaiduToken, String> {
        let (refresh_token, fallback_expires_at, fallback_refresh_token) = {
            let token = self
                .token
                .lock()
                .map_err(|_| "百度网盘授权状态不可用".to_string())?;
            let refresh_token = token
                .refresh_token
                .as_deref()
                .filter(|value| !value.trim().is_empty())
                .ok_or_else(|| {
                    "百度网盘授权即将过期，但没有 refresh token，请重新授权".to_string()
                })?
                .to_string();
            (refresh_token, token.expires_at, token.refresh_token.clone())
        };
        let response = self
            .client
            .get(&self.endpoints.oauth_token_url)
            .timeout(Duration::from_secs(30))
            .query(&[
                ("grant_type", "refresh_token"),
                ("refresh_token", refresh_token.as_str()),
                ("client_id", context.app_key.as_str()),
                ("client_secret", context.secret_key.as_str()),
            ])
            .send()
            .map_err(|error| format!("请求百度 Token 刷新失败：{}", safe_network_error(error)))?;
        let status = response.status();
        let body = response.text().map_err(|error| {
            format!("读取百度 Token 刷新响应失败：{}", safe_network_error(error))
        })?;
        let value = serde_json::from_str::<serde_json::Value>(&body)
            .map_err(|error| format!("百度 Token 刷新返回非 JSON：HTTP {status}，{error}"))?;
        let parsed = serde_json::from_value::<OAuthTokenResponse>(value.clone())
            .map_err(|error| format!("百度 Token 刷新响应格式无效：{error}"))?;
        if let Some(error_code) = parsed.error.as_deref() {
            let description = parsed
                .error_description
                .as_deref()
                .unwrap_or("未知授权错误");
            return Err(format!(
                "百度 Token 自动刷新失败：{description} ({error_code})"
            ));
        }
        if !status.is_success() {
            return Err(format!("百度 Token 自动刷新失败：HTTP {status}"));
        }
        let access_token = parsed
            .access_token
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| "百度 Token 刷新响应缺少 access_token".to_string())?;
        Ok(BaiduToken {
            access_token,
            expires_at: parsed
                .expires_in
                .map(|seconds| now_millis().saturating_add(seconds.saturating_mul(1000)))
                .or(fallback_expires_at),
            refresh_token: parsed
                .refresh_token
                .filter(|value| !value.trim().is_empty())
                .or(fallback_refresh_token),
        })
    }

    pub fn list(&self, remote_dir: &str) -> Result<Vec<RemoteFile>, String> {
        let mut start = 0usize;
        let mut result = Vec::new();
        loop {
            let page = self.list_page(remote_dir, start, 1000)?;
            let page_len = page.files.len();
            result.extend(page.files);
            if page_len == 0 || !page.has_more {
                break;
            }
            start = start.saturating_add(page_len);
        }
        Ok(result)
    }

    pub fn list_page(
        &self,
        remote_dir: &str,
        start: usize,
        limit: usize,
    ) -> Result<RemoteFilePage, String> {
        self.list_page_if_exists(remote_dir, start, limit)?
            .ok_or_else(|| "读取百度网盘文件列表失败：目录不存在 (-9)".to_string())
    }

    pub fn list_if_exists(&self, remote_dir: &str) -> Result<Option<Vec<RemoteFile>>, String> {
        list_directory_if_exists(remote_dir, |directory, start| {
            self.list_page_if_exists(directory, start, 1000)
        })
    }

    fn list_page_if_exists(
        &self,
        remote_dir: &str,
        start: usize,
        limit: usize,
    ) -> Result<Option<RemoteFilePage>, String> {
        let url = format!("{}/rest/2.0/xpan/file", self.endpoints.api_base);
        let limit = limit.clamp(1, 1000);
        let value = self.request_json_value(
            |client, token| {
                client
                    .get(&url)
                    .query(&[
                        ("method", "list"),
                        ("dir", remote_dir),
                        ("order", "name"),
                        ("start", &start.to_string()),
                        ("limit", &limit.to_string()),
                        ("web", "1"),
                        ("folder", "0"),
                        ("access_token", token),
                    ])
                    .send()
            },
            "读取百度网盘文件列表",
        )?;
        parse_file_list(value, limit)
    }

    pub fn quota(&self) -> Result<BaiduQuota, String> {
        let url = format!("{}/api/quota", self.endpoints.api_base);
        let body: QuotaResponse = self.request_json(
            |client, token| {
                client
                    .get(&url)
                    .query(&[
                        ("access_token", token),
                        ("checkfree", "1"),
                        ("checkexpire", "1"),
                    ])
                    .send()
            },
            "读取百度网盘空间",
        )?;
        Ok(BaiduQuota {
            total: body.total,
            used: body.used,
            free: body.free,
            expires_soon: body.expire,
        })
    }

    pub fn delete_file(&self, remote_path: &str) -> Result<(), String> {
        let filelist = serde_json::to_string(&[remote_path])
            .map_err(|error| format!("生成百度删除请求失败：{error}"))?;
        let url = format!("{}/rest/2.0/xpan/file", self.endpoints.api_base);
        let _: serde_json::Value = self.request_json(
            |client, token| {
                client
                    .post(&url)
                    .query(&[
                        ("method", "filemanager"),
                        ("opera", "delete"),
                        ("access_token", token),
                    ])
                    .form(&[("async", "0"), ("filelist", filelist.as_str())])
                    .send()
            },
            "删除百度网盘本体包",
        )?;
        Ok(())
    }

    pub fn ensure_directory(&self, remote_dir: &str) -> Result<(), String> {
        let mut current = String::new();
        for component in remote_dir
            .split('/')
            .filter(|component| !component.is_empty())
        {
            current.push('/');
            current.push_str(component);
            match self.list(&current) {
                Ok(_) => continue,
                Err(error) if !error.contains("(-9)") && !error.contains("(-8)") => {
                    return Err(error)
                }
                Err(_) => {}
            }
            let url = format!("{}/rest/2.0/xpan/file", self.endpoints.api_base);
            let value = self.request_json_value(
                |client, token| {
                    client
                        .post(&url)
                        .query(&[("method", "create"), ("access_token", token)])
                        .form(&[("path", current.as_str()), ("isdir", "1"), ("rtype", "3")])
                        .send()
                },
                "创建百度网盘目录",
            )?;
            if value.get("errno").and_then(serde_json::Value::as_i64) == Some(-8) {
                continue;
            }
            let _: serde_json::Value = parse_value(value, "创建百度网盘目录")?;
        }
        Ok(())
    }

    pub fn upload_file(
        &self,
        local_path: &Path,
        remote_path: &str,
        expected_sha256: Option<&str>,
        on_progress: impl Fn(u8, &str) -> bool + Send,
    ) -> Result<RemoteFile, String> {
        let metadata =
            fs::metadata(local_path).map_err(|err| format!("读取待上传本体包失败：{err}"))?;
        let total_size = metadata.len();
        let initial_modified = metadata.modified().ok();
        if total_size == 0 {
            return Err("不能上传空的本体包".to_string());
        }
        let (block_md5, actual_sha256) = block_md5_list(local_path, total_size, |processed| {
            let percent = ((processed as u128 * 100) / total_size.max(1) as u128) as u8;
            let progress = 2 + (u16::from(percent) * 3 / 100) as u8;
            on_progress(progress.min(5), "正在计算本体包分片校验")
        })?;
        if let Some(expected) = expected_sha256.filter(|value| !value.trim().is_empty()) {
            if !actual_sha256.eq_ignore_ascii_case(expected.trim()) {
                return Err("上传前本体 ZIP 哈希校验失败，文件可能已被修改".to_string());
            }
        }
        let current_metadata =
            fs::metadata(local_path).map_err(|err| format!("重新读取待上传本体包失败：{err}"))?;
        if current_metadata.len() != total_size
            || current_metadata.modified().ok() != initial_modified
        {
            return Err("本体 ZIP 在上传前发生变化，请重新创建本体包".to_string());
        }
        let block_list = serde_json::to_string(&block_md5)
            .map_err(|err| format!("生成百度分片清单失败：{err}"))?;
        let url = format!("{}/rest/2.0/xpan/file", self.endpoints.api_base);
        let precreate: PrecreateResponse = self.request_json(
            |client, token| {
                client
                    .post(&url)
                    .query(&[("method", "precreate"), ("access_token", token)])
                    .form(&[
                        ("path", remote_path),
                        ("size", &total_size.to_string()),
                        ("isdir", "0"),
                        ("autoinit", "1"),
                        ("block_list", &block_list),
                        ("rtype", "3"),
                    ])
                    .send()
            },
            "百度预创建",
        )?;
        let upload_id = precreate
            .uploadid
            .ok_or_else(|| "百度预创建未返回 uploadid".to_string())?;
        let url = format!("{}/rest/2.0/pcs/file", self.endpoints.upload_api_base);
        let located: LocateResponse = self.request_json(
            |client, token| {
                client
                    .get(&url)
                    .query(&[
                        ("method", "locateupload"),
                        ("appid", "250528"),
                        ("access_token", token),
                        ("path", remote_path),
                        ("uploadid", upload_id.as_str()),
                        ("upload_version", "2.0"),
                    ])
                    .send()
            },
            "定位百度上传服务器",
        )?;
        let host_pool = UploadHostPool::from_locate(located)?;
        let chunk_count = block_md5.len();
        if !on_progress(8, "已完成本体包校验，正在准备上传") {
            return Err("任务已取消".to_string());
        }
        let concurrency = UPLOAD_CONCURRENCY.min(chunk_count);
        let next_chunk = AtomicUsize::new(0);
        let completed_count = AtomicUsize::new(0);
        let remaining_workers = AtomicUsize::new(concurrency);
        let uploaded_bytes = Arc::new(AtomicU64::new(0));
        let aborted = Arc::new(AtomicBool::new(false));
        let first_error = Mutex::new(None::<String>);
        let reporter_signal = (Mutex::new((false, false)), Condvar::new());

        let record_error = |message: String| {
            aborted.store(true, Ordering::Relaxed);
            if let Ok(mut guard) = first_error.lock() {
                if guard.is_none() {
                    *guard = Some(message);
                }
            }
        };
        let notify_progress = || {
            if let Ok(mut guard) = reporter_signal.0.lock() {
                guard.0 = true;
                reporter_signal.1.notify_one();
            }
        };

        std::thread::scope(|s| {
            for _ in 0..concurrency {
                s.spawn(|| {
                    struct WorkerExitGuard<'a> {
                        remaining: &'a AtomicUsize,
                        signal: &'a (Mutex<(bool, bool)>, Condvar),
                    }
                    impl Drop for WorkerExitGuard<'_> {
                        fn drop(&mut self) {
                            if self.remaining.fetch_sub(1, Ordering::SeqCst) == 1 {
                                if let Ok(mut guard) = self.signal.0.lock() {
                                    guard.1 = true;
                                    self.signal.1.notify_all();
                                }
                            }
                        }
                    }
                    let _exit_guard = WorkerExitGuard {
                        remaining: &remaining_workers,
                        signal: &reporter_signal,
                    };

                    let mut file = match fs::File::open(local_path) {
                        Ok(f) => f,
                        Err(err) => {
                            record_error(format!("打开待上传本体包失败：{err}"));
                            return;
                        }
                    };
                    while !aborted.load(Ordering::Relaxed) {
                        let index = next_chunk.fetch_add(1, Ordering::SeqCst);
                        if index >= chunk_count {
                            break;
                        }
                        let offset = index as u64 * CHUNK_SIZE;
                        let length = (total_size.saturating_sub(offset)).min(CHUNK_SIZE) as usize;
                        if let Err(err) = file.seek(std::io::SeekFrom::Start(offset)) {
                            record_error(format!("定位本体包分片偏移失败：{err}"));
                            break;
                        }
                        let mut bytes = vec![0u8; length];
                        if let Err(err) = file.read_exact(&mut bytes) {
                            record_error(format!("读取本体包分片失败：{err}"));
                            break;
                        }
                        if md5_hex(&bytes) != block_md5[index] {
                            record_error(
                                "本体 ZIP 在上传过程中发生变化，请重新创建本体包".to_string(),
                            );
                            break;
                        }

                        let operation = format!("上传百度本体包分片 {}/{}", index + 1, chunk_count);
                        let partseq = index.to_string();
                        let upload_result = run_with_host_failover(
                            &host_pool,
                            bytes.len(),
                            || aborted.load(Ordering::Relaxed),
                            std::thread::sleep,
                            |host_index, host| {
                                let upload_url = format!("{host}/rest/2.0/pcs/superfile2");
                                self.request_json_with_attempts::<serde_json::Value, _>(
                                    |client, token| {
                                        let reader = ProgressReader::new(
                                            Cursor::new(bytes.clone()),
                                            uploaded_bytes.clone(),
                                            aborted.clone(),
                                        );
                                        let part = multipart::Part::reader_with_length(
                                            reader,
                                            bytes.len() as u64,
                                        )
                                        .file_name("package.zip");
                                        let form = multipart::Form::new().part("file", part);
                                        client
                                            .post(&upload_url)
                                            .query(&[
                                                ("method", "upload"),
                                                ("access_token", token),
                                                ("type", "tmpfile"),
                                                ("path", remote_path),
                                                ("uploadid", upload_id.as_str()),
                                                ("upload_version", "2.0"),
                                                ("partseq", partseq.as_str()),
                                            ])
                                            .multipart(form)
                                            .send()
                                    },
                                    &operation,
                                    1,
                                )
                                .inspect_err(|err| {
                                    if host_pool.len() > 1 && !is_non_retryable_upload_error(err) {
                                        crate::logging::warn(format!(
                                            "{operation} 在节点 {}/{}（{host}）失败，准备切换备用节点：{err}",
                                            host_index + 1,
                                            host_pool.len()
                                        ));
                                    }
                                })
                            },
                        );

                        if let Err(err) = upload_result {
                            record_error(err);
                            break;
                        }

                        completed_count.fetch_add(1, Ordering::SeqCst);
                        notify_progress();
                    }
                });
            }

            let mut speed_tracker = UploadSpeedTracker::new(Instant::now());
            let mut last_emit = Instant::now() - UPLOAD_PROGRESS_TICK;
            let mut last_reported_chunks = usize::MAX;
            loop {
                let (dirty, all_done) = {
                    let mut guard = reporter_signal
                        .0
                        .lock()
                        .unwrap_or_else(|err| err.into_inner());
                    if !guard.0 && !guard.1 {
                        let (next_guard, _) = reporter_signal
                            .1
                            .wait_timeout(guard, UPLOAD_PROGRESS_TICK)
                            .unwrap_or_else(|err| err.into_inner());
                        guard = next_guard;
                    }
                    let state = *guard;
                    guard.0 = false;
                    state
                };

                let now = Instant::now();
                let sent_total = uploaded_bytes.load(Ordering::Relaxed);
                let finished = completed_count.load(Ordering::SeqCst);
                let speed_bps = speed_tracker.sample(sent_total, now);

                let should_emit = all_done
                    || now.saturating_duration_since(last_emit) >= UPLOAD_PROGRESS_TICK
                    || (dirty
                        && finished != last_reported_chunks
                        && now.saturating_duration_since(last_emit) >= Duration::from_millis(250));
                if should_emit && !aborted.load(Ordering::Relaxed) {
                    let progress_pct = 10 + ((finished * 80) / chunk_count.max(1)) as u8;
                    let (active_host_index, _) = host_pool.current();
                    let progress_msg = format_upload_progress_message(
                        finished,
                        chunk_count,
                        speed_bps,
                        active_host_index,
                        host_pool.len(),
                    );
                    last_emit = now;
                    last_reported_chunks = finished;
                    if !on_progress(progress_pct, &progress_msg) {
                        record_error("任务已取消".to_string());
                    }
                }
                if all_done {
                    break;
                }
            }
        });

        if let Some(err) = first_error.into_inner().unwrap() {
            return Err(err);
        }
        let url = format!("{}/rest/2.0/xpan/file", self.endpoints.api_base);
        let created: CreatedFileResponse = self.request_json(
            |client, token| {
                client
                    .post(&url)
                    .query(&[("method", "create"), ("access_token", token)])
                    .form(&[
                        ("path", remote_path),
                        ("size", &total_size.to_string()),
                        ("isdir", "0"),
                        ("uploadid", upload_id.as_str()),
                        ("block_list", &block_list),
                        ("rtype", "3"),
                        ("is_revision", "1"),
                    ])
                    .send()
            },
            "提交百度本体包",
        )?;
        on_progress(100, "本体包上传完成");
        Ok(RemoteFile {
            path: remote_path.to_string(),
            fs_id: created.fs_id,
            size: created.size.max(total_size),
            md5: created.md5,
            is_dir: false,
            server_mtime: created.server_mtime.or(created.mtime),
        })
    }

    pub fn download_file(
        &self,
        remote: &RemoteFile,
        target_path: &Path,
        on_progress: impl Fn(u8, &str) -> bool,
    ) -> Result<String, String> {
        let fsids = serde_json::to_string(&[remote.fs_id])
            .map_err(|err| format!("生成百度下载请求失败：{err}"))?;
        let url = format!("{}/rest/2.0/xpan/multimedia", self.endpoints.api_base);
        let metadata: MetaResponse = self.request_json(
            |client, token| {
                client
                    .get(&url)
                    .query(&[
                        ("method", "filemetas"),
                        ("access_token", token),
                        ("fsids", fsids.as_str()),
                        ("dlink", "1"),
                    ])
                    .send()
            },
            "读取百度本体包下载地址",
        )?;
        let dlink = metadata
            .list
            .and_then(|list| list.into_iter().next())
            .and_then(|item| item.dlink)
            .ok_or_else(|| "百度未返回本体包下载地址".to_string())?;
        let response = self.send_raw(
            |client, token| client.get(&dlink).query(&[("access_token", token)]).send(),
            "下载百度本体包",
        )?;
        if !response.status().is_success() {
            return Err(format!("下载百度本体包失败：HTTP {}", response.status()));
        }
        Self::write_download(response, remote.size, target_path, on_progress)
    }

    fn write_download(
        mut response: impl Read,
        expected_size: u64,
        target_path: &Path,
        on_progress: impl Fn(u8, &str) -> bool,
    ) -> Result<String, String> {
        let parent = target_path
            .parent()
            .ok_or_else(|| "本体包下载路径无父目录".to_string())?;
        fs::create_dir_all(parent).map_err(|err| format!("创建本体包下载目录失败：{err}"))?;
        let temporary = download_temp_path(target_path);
        let file = fs::File::create(&temporary)
            .map_err(|err| format!("创建本体包下载临时文件失败：{err}"))?;
        // 从建文件起就由守卫负责清理：下面有 5 条提前返回路径（读、写、取消、flush、
        // sync），逐条手写 remove_file 一定会漏掉几条。提交成功后 disarm。
        let mut temp_guard = DownloadTempGuard {
            path: Some(temporary.clone()),
        };
        let mut output = BufWriter::with_capacity(4 * 1024 * 1024, file);
        let mut hasher = Sha256::new();
        let mut written = 0u64;
        let mut buffer = vec![0u8; 1024 * 1024];
        loop {
            let read = response
                .read(&mut buffer)
                .map_err(|err| format!("读取百度本体包失败：{err}"))?;
            if read == 0 {
                break;
            }
            let next_size = written.saturating_add(read as u64);
            if next_size > expected_size {
                return Err(format!(
                    "本体包下载大小不匹配：超过预期的 {expected_size} 字节"
                ));
            }
            output
                .write_all(&buffer[..read])
                .map_err(|err| format!("写入本体包下载文件失败：{err}"))?;
            hasher.update(&buffer[..read]);
            written = next_size;
            if !on_progress(
                5 + ((u128::from(written) * 90) / u128::from(expected_size.max(1))) as u8,
                &format!(
                    "正在下载本体包 {} / {} MB",
                    written / 1024 / 1024,
                    expected_size / 1024 / 1024
                ),
            ) {
                // `output` 先于守卫析构，Windows 上文件句柄关掉后才能删。
                drop(output);
                return Err("任务已取消".to_string());
            }
        }
        output
            .flush()
            .map_err(|err| format!("刷新本体包下载文件失败：{err}"))?;
        output
            .get_ref()
            .sync_all()
            .map_err(|err| format!("同步本体包下载文件失败：{err}"))?;
        drop(output);
        if written != expected_size {
            return Err(format!(
                "本体包下载大小不匹配：{} / {}",
                written, expected_size
            ));
        }
        fs::rename(&temporary, target_path)
            .map_err(|err| format!("提交本体包下载文件失败：{err}"))?;
        // 已重命名到目标路径，别再让守卫删它。
        temp_guard.disarm();
        let sha256_hex = hex::encode(hasher.finalize());
        on_progress(100, "本体包下载完成");
        Ok(sha256_hex)
    }

    fn send_with_retry<F>(
        &self,
        request: F,
        token: &str,
        operation: &str,
    ) -> Result<Response, String>
    where
        F: FnMut(&Client, &str) -> Result<Response, reqwest::Error>,
    {
        self.send_with_retry_attempts(request, token, operation, MAX_REQUEST_ATTEMPTS)
    }

    fn send_with_retry_attempts<F>(
        &self,
        mut request: F,
        token: &str,
        operation: &str,
        max_attempts: usize,
    ) -> Result<Response, String>
    where
        F: FnMut(&Client, &str) -> Result<Response, reqwest::Error>,
    {
        let attempts = max_attempts.max(1);
        let mut last_error = None;
        for attempt in 0..attempts {
            self.synchronize_authorization()?;
            let response = request(&self.client, token);
            self.synchronize_authorization()?;
            match response {
                Ok(response)
                    if response.status().is_success()
                        || !is_retryable_status(response.status()) =>
                {
                    return Ok(response)
                }
                Ok(response) => {
                    if attempt + 1 == attempts {
                        return Ok(response);
                    }
                    last_error = Some(format!("HTTP {}", response.status()));
                }
                Err(error) => {
                    let message = safe_network_error(error);
                    if attempt + 1 == attempts {
                        return Err(format!("{operation}失败：{message}"));
                    }
                    last_error = Some(message);
                }
            }
            std::thread::sleep(Duration::from_millis(250 * (attempt as u64 + 1)));
        }
        Err(format!(
            "{operation}失败：{}",
            last_error.unwrap_or_else(|| "未知网络错误".to_string())
        ))
    }

    /// 发送请求并返回 JSON 响应体（不做 errno 校验）。
    ///
    /// 遇到鉴权失败（HTTP 401 或百度返回的鉴权类 `errno`）时刷新授权后重放一次，
    /// 让长任务不会因为 access token 中途到期而整体失败。
    fn request_json_value<F>(
        &self,
        build: F,
        operation: &str,
    ) -> Result<serde_json::Value, String>
    where
        F: FnMut(&Client, &str) -> Result<Response, reqwest::Error>,
    {
        self.request_json_value_with_attempts(build, operation, MAX_REQUEST_ATTEMPTS)
    }

    fn request_json_value_with_attempts<F>(
        &self,
        mut build: F,
        operation: &str,
        max_attempts: usize,
    ) -> Result<serde_json::Value, String>
    where
        F: FnMut(&Client, &str) -> Result<Response, reqwest::Error>,
    {
        let mut refreshed = false;
        loop {
            let token = self.access_token()?;
            let response =
                self.send_with_retry_attempts(&mut build, &token, operation, max_attempts)?;
            let status = response.status();
            let body = response.text().map_err(|error| {
                format!("{operation}读取响应失败：{}", safe_network_error(error))
            })?;
            self.synchronize_authorization()?;
            let value = serde_json::from_str::<serde_json::Value>(&body);
            let auth_failure = status.as_u16() == 401
                || value
                    .as_ref()
                    .is_ok_and(|value| is_auth_failure(status, value));
            if auth_failure {
                if refreshed {
                    return Err(format!("{operation}授权仍然无效，请重新授权"));
                }
                refreshed = true;
                self.refresh_for_request(&token, operation)?;
                continue;
            }
            let value = value.map_err(|_| format!("{operation}返回非 JSON：HTTP {status}"))?;
            if !status.is_success() {
                return Err(format!("{operation}失败：HTTP {status}"));
            }
            return Ok(value);
        }
    }

    fn request_json<T, F>(&self, build: F, operation: &str) -> Result<T, String>
    where
        T: for<'de> Deserialize<'de>,
        F: FnMut(&Client, &str) -> Result<Response, reqwest::Error>,
    {
        self.request_json_with_attempts(build, operation, MAX_REQUEST_ATTEMPTS)
    }

    fn request_json_with_attempts<T, F>(
        &self,
        build: F,
        operation: &str,
        max_attempts: usize,
    ) -> Result<T, String>
    where
        T: for<'de> Deserialize<'de>,
        F: FnMut(&Client, &str) -> Result<Response, reqwest::Error>,
    {
        let value = self.request_json_value_with_attempts(build, operation, max_attempts)?;
        parse_value(value, operation)
    }

    /// 发送不解析 JSON 的请求（例如直链下载）；遇到 HTTP 401 会刷新授权后重放一次。
    fn send_raw<F>(&self, mut build: F, operation: &str) -> Result<Response, String>
    where
        F: FnMut(&Client, &str) -> Result<Response, reqwest::Error>,
    {
        let mut refreshed = false;
        loop {
            let token = self.access_token()?;
            let response = self.send_with_retry(&mut build, &token, operation)?;
            if response.status().as_u16() == 401 {
                if refreshed {
                    return Err(format!("{operation}授权仍然无效，请重新授权"));
                }
                refreshed = true;
                self.refresh_for_request(&token, operation)?;
                continue;
            }
            return Ok(response);
        }
    }

    fn refresh_for_request(&self, rejected_token: &str, operation: &str) -> Result<(), String> {
        match self.refresh_token(Some(rejected_token)) {
            Ok(true) => Ok(()),
            Ok(false) => Err(format!(
                "{operation}授权已失效，缺少自动刷新凭据，请重新授权"
            )),
            Err(error) => Err(format!("{operation}鉴权失败；自动刷新未完成：{error}")),
        }
    }
}

struct UploadHostState {
    active_index: usize,
    slow_streak: usize,
    last_switch: Option<Instant>,
}

/// 百度 `locateupload` 返回的上传节点池，支持故障自动切换与持续低速自动轮换。
struct UploadHostPool {
    hosts: Vec<String>,
    state: Mutex<UploadHostState>,
}

impl UploadHostPool {
    fn from_locate(located: LocateResponse) -> Result<Self, String> {
        let mut hosts = Vec::new();
        let mut seen = HashSet::new();
        let candidates = located
            .servers
            .unwrap_or_default()
            .into_iter()
            .chain(located.bak_servers.unwrap_or_default())
            .filter_map(|item| item.server)
            .chain(located.host);
        for raw in candidates {
            let trimmed = raw.trim().trim_end_matches('/');
            if trimmed.is_empty() {
                continue;
            }
            let normalized = if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
                trimmed.to_string()
            } else {
                format!("https://{trimmed}")
            };
            let key = normalized.to_ascii_lowercase();
            if seen.insert(key) {
                hosts.push(normalized);
            }
        }
        if hosts.is_empty() {
            return Err("百度未返回可用上传服务器".to_string());
        }
        Ok(Self {
            hosts,
            state: Mutex::new(UploadHostState {
                active_index: 0,
                slow_streak: 0,
                last_switch: None,
            }),
        })
    }

    fn len(&self) -> usize {
        self.hosts.len()
    }

    fn current(&self) -> (usize, String) {
        let index = self
            .state
            .lock()
            .map(|guard| guard.active_index)
            .unwrap_or(0);
        (index, self.hosts[index].clone())
    }

    fn host_at(&self, index: usize) -> &str {
        &self.hosts[index % self.hosts.len()]
    }

    fn promote(&self, index: usize, now: Instant) {
        if let Ok(mut guard) = self.state.lock() {
            let normalized = index % self.hosts.len();
            if guard.active_index != normalized {
                guard.active_index = normalized;
                guard.slow_streak = 0;
                guard.last_switch = Some(now);
            }
        }
    }

    fn rotate_on_failure(&self, failed_index: usize, now: Instant) -> Option<(usize, String)> {
        if self.hosts.len() <= 1 {
            return None;
        }
        let mut guard = self.state.lock().ok()?;
        let normalized_failed = failed_index % self.hosts.len();
        if guard.active_index == normalized_failed {
            let next = (normalized_failed + 1) % self.hosts.len();
            guard.active_index = next;
            guard.slow_streak = 0;
            guard.last_switch = Some(now);
            Some((next, self.hosts[next].clone()))
        } else {
            Some((guard.active_index, self.hosts[guard.active_index].clone()))
        }
    }

    fn record_chunk_result(
        &self,
        host_index: usize,
        bytes: usize,
        elapsed: Duration,
        now: Instant,
    ) -> Option<(usize, String)> {
        if self.hosts.len() <= 1 || bytes < SLOW_CHUNK_MIN_BYTES {
            return None;
        }
        let speed_bps = bytes as f64 / elapsed.as_secs_f64().max(0.001);
        let mut guard = self.state.lock().ok()?;
        if host_index % self.hosts.len() != guard.active_index {
            return None;
        }
        if speed_bps < SLOW_CHUNK_SPEED_THRESHOLD_BPS {
            guard.slow_streak += 1;
            let cooldown_ready = guard
                .last_switch
                .is_none_or(|last| now.saturating_duration_since(last) >= HOST_SWITCH_COOLDOWN);
            if guard.slow_streak >= SLOW_CHUNKS_BEFORE_SWITCH && cooldown_ready {
                let next = (guard.active_index + 1) % self.hosts.len();
                guard.active_index = next;
                guard.slow_streak = 0;
                guard.last_switch = Some(now);
                return Some((next, self.hosts[next].clone()));
            }
        } else {
            guard.slow_streak = 0;
        }
        None
    }
}

fn is_non_retryable_upload_error(error: &str) -> bool {
    error == "任务已取消" || error == AUTHORIZATION_CHANGED || authorization_required(error)
}

fn run_with_host_failover<T>(
    host_pool: &UploadHostPool,
    chunk_bytes: usize,
    is_aborted: impl Fn() -> bool,
    mut sleep: impl FnMut(Duration),
    mut attempt_upload: impl FnMut(usize, &str) -> Result<T, String>,
) -> Result<T, String> {
    let total_attempts = host_pool.len().max(MAX_REQUEST_ATTEMPTS);
    let (start_index, _) = host_pool.current();
    let mut last_error = None;

    for attempt in 0..total_attempts {
        if is_aborted() {
            return Err("任务已取消".to_string());
        }
        let host_index = (start_index + attempt) % host_pool.len();
        let host = host_pool.host_at(host_index);
        let started = Instant::now();
        match attempt_upload(host_index, host) {
            Ok(value) => {
                let now = Instant::now();
                if host_index != start_index {
                    host_pool.promote(host_index, now);
                    crate::logging::info(format!(
                        "已切换至备用上传节点 {}/{}（{host}）并上传成功",
                        host_index + 1,
                        host_pool.len()
                    ));
                }
                if let Some((next_index, next_host)) = host_pool.record_chunk_result(
                    host_index,
                    chunk_bytes,
                    now.saturating_duration_since(started),
                    now,
                ) {
                    crate::logging::warn(format!(
                        "上传节点 {}/{}（{host}）连续低速，自动切换至备用节点 {}/{}（{next_host}）",
                        host_index + 1,
                        host_pool.len(),
                        next_index + 1,
                        host_pool.len()
                    ));
                }
                return Ok(value);
            }
            Err(error) => {
                if is_aborted() {
                    return Err("任务已取消".to_string());
                }
                if is_non_retryable_upload_error(&error) {
                    return Err(error);
                }
                last_error = Some(error);
                if attempt + 1 < total_attempts {
                    host_pool.rotate_on_failure(host_index, Instant::now());
                    sleep(Duration::from_millis(250 * (attempt as u64 + 1)));
                }
            }
        }
    }

    Err(last_error.unwrap_or_else(|| "上传分片失败：未知网络错误".to_string()))
}

struct ProgressReader {
    inner: Cursor<Vec<u8>>,
    uploaded_bytes: Arc<AtomicU64>,
    aborted: Arc<AtomicBool>,
}

impl ProgressReader {
    fn new(inner: Cursor<Vec<u8>>, uploaded_bytes: Arc<AtomicU64>, aborted: Arc<AtomicBool>) -> Self {
        Self {
            inner,
            uploaded_bytes,
            aborted,
        }
    }
}

impl Read for ProgressReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.aborted.load(Ordering::Relaxed) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Interrupted,
                "upload cancelled",
            ));
        }
        let count = self.inner.read(buf)?;
        if count > 0 {
            self.uploaded_bytes
                .fetch_add(count as u64, Ordering::Relaxed);
        }
        Ok(count)
    }
}

struct UploadSpeedTracker {
    started_at: Instant,
    samples: VecDeque<(Instant, u64)>,
}

impl UploadSpeedTracker {
    fn new(started_at: Instant) -> Self {
        let mut samples = VecDeque::new();
        samples.push_back((started_at, 0));
        Self {
            started_at,
            samples,
        }
    }

    fn sample(&mut self, total_bytes: u64, now: Instant) -> Option<f64> {
        let should_coalesce = self.samples.len() > 1
            && self
                .samples
                .back()
                .is_some_and(|(last_time, _)| {
                    now.saturating_duration_since(*last_time) < Duration::from_millis(200)
                });
        if should_coalesce {
            if let Some(last) = self.samples.back_mut() {
                last.1 = total_bytes;
            }
        } else {
            self.samples.push_back((now, total_bytes));
        }

        while self.samples.len() > 2 {
            let next_age = self
                .samples
                .get(1)
                .map(|(t, _)| now.saturating_duration_since(*t))
                .unwrap_or_default();
            if next_age >= UPLOAD_SPEED_WINDOW {
                self.samples.pop_front();
            } else {
                break;
            }
        }

        let (anchor_time, anchor_bytes) = self.samples.front().copied().unwrap_or((self.started_at, 0));
        let elapsed = now.saturating_duration_since(anchor_time);
        if elapsed < Duration::from_millis(150) {
            return None;
        }
        let delta_bytes = total_bytes.saturating_sub(anchor_bytes);
        Some(delta_bytes as f64 / elapsed.as_secs_f64())
    }
}

fn format_transfer_speed(bytes_per_sec: f64) -> String {
    if !bytes_per_sec.is_finite() || bytes_per_sec <= 0.0 {
        return "0 B/s".to_string();
    }
    if bytes_per_sec < 1024.0 {
        format!("{bytes_per_sec:.0} B/s")
    } else if bytes_per_sec < 1024.0 * 1024.0 {
        format!("{:.1} KB/s", bytes_per_sec / 1024.0)
    } else {
        format!("{:.2} MB/s", bytes_per_sec / (1024.0 * 1024.0))
    }
}

fn format_upload_progress_message(
    finished_chunks: usize,
    chunk_count: usize,
    speed_bps: Option<f64>,
    active_host_index: usize,
    host_count: usize,
) -> String {
    let mut message = format!("正在上传本体包分片 {finished_chunks}/{chunk_count}");
    if let Some(bps) = speed_bps {
        message.push_str(" · ");
        message.push_str(&format_transfer_speed(bps));
    }
    if host_count > 1 && active_host_index > 0 {
        message.push_str(&format!(
            " · 备用节点 {}/{host_count}",
            active_host_index + 1
        ));
    }
    message
}

/// 一次下载所用的临时文件路径：与目标同目录，名字里带随机后缀。
///
/// 两条约束决定了这个名字的写法：
///
/// 1. **必须唯一**。此前用 `target_path.with_extension("download.tmp")`，同一个目标
///    路径就会推出同一个临时文件名 —— 并发（或重入）下载同一目标时两边会往同一个
///    文件里写，互相截断，最后要么哈希校验失败、要么把半截文件 rename 成成品。
/// 2. **必须与目标同目录**。否则最后那步是跨卷移动，在 Windows 上会退化成「复制 +
///    删除」，几 GB 的本体包要白白多写一遍磁盘。
///
/// 用 `with_file_name` 而不是 `with_extension`：后者会把目标原有的扩展名**替换**掉
/// （`...v1.0.7.zip` 变成 `...v1.0.download.tmp`），而这里要在原名后面追加。
fn download_temp_path(target_path: &Path) -> PathBuf {
    let name = target_path
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| "download".to_string());
    target_path.with_file_name(format!("{name}.{}.download-tmp", Uuid::new_v4().simple()))
}

/// 下载临时文件的清理守卫。
///
/// `download_file` 有 5 条提前返回路径（读、写、取消、flush、sync），逐条手写
/// `remove_file` 一定会漏 —— 此前漏掉的正是「读取失败」那条，于是一个注定失败、
/// 又要重试的下载会不断在磁盘上堆残留。提交成功后调 `disarm` 把它排除。
///
/// 与 `cloud_save_service::TemporaryFileGuard` 同形，只是那个不带解除语义（它守的
/// 文件永远不该变成成品）。
struct DownloadTempGuard {
    /// `Some` 表示文件仍归守卫管；`None` 表示已提交，别再删。
    path: Option<PathBuf>,
}

impl DownloadTempGuard {
    /// 提交成功后调用：文件已 rename 成目标路径，不再该由守卫删除。
    fn disarm(&mut self) {
        self.path = None;
    }
}

impl Drop for DownloadTempGuard {
    fn drop(&mut self) {
        if let Some(path) = &self.path {
            // 句柄未关时 Windows 删不掉，而这里是尽力而为的兜底，失败不掩盖真实错误。
            let _ = fs::remove_file(path);
        }
    }
}

/// 把 reqwest 的网络错误转成可以写进日志、回显给前端的文本。
///
/// 百度 OpenAPI 强制把 access/refresh token、client_secret 放在查询串里，
/// 而 `reqwest::Error` 的 `Display`（以及 `Debug`）会原样带上请求 URL：直接
/// 格式化的话，凭据就顺着「命令返回值 → 前端 → 日志」这条链路落到磁盘上。
/// 这里统一先 `without_url()` 去掉 URL，只留下错误类型与原因。
///
/// 所有把 `reqwest::Error` 变成字符串的地方都必须经过它 —— 单独一处的
/// `.send()` 忘掉处理，就是一次完整的凭据泄露。
pub fn safe_network_error(error: reqwest::Error) -> String {
    error.without_url().to_string()
}

fn is_retryable_status(status: reqwest::StatusCode) -> bool {
    status.as_u16() == 408 || status.as_u16() == 429 || status.is_server_error()
}

/// 判断响应是否表示「授权失效」——这类失败只有在刷新 token 后重放才可能成功。
///
/// 百度网盘的接口在 token 失效时不一定返回 401：常见的是 HTTP 200 配合
/// `errno` 为 `-6`（无权限）、`110`（token 无效）或 `111`（token 已过期）。
fn is_auth_failure(status: reqwest::StatusCode, value: &serde_json::Value) -> bool {
    if status.as_u16() == 401 {
        return true;
    }
    if matches!(
        value.get("errno").and_then(serde_json::Value::as_i64),
        Some(-6) | Some(110) | Some(111)
    ) {
        return true;
    }
    if matches!(
        value.get("error_code").and_then(serde_json::Value::as_i64),
        Some(-6) | Some(110) | Some(111)
    ) {
        return true;
    }
    matches!(
        value.get("error").and_then(serde_json::Value::as_str),
        Some("invalid_token") | Some("expired_token")
    )
}

fn authorization_required(error: &str) -> bool {
    [
        "重新授权",
        "invalid_grant",
        "invalid_client",
        "invalid_token",
        "expired_token",
    ]
    .iter()
    .any(|marker| error.contains(marker))
}

fn token_needs_refresh(expires_at: Option<u64>) -> bool {
    expires_at.is_some_and(|value| value <= now_millis().saturating_add(TOKEN_REFRESH_LEEWAY_MS))
}

fn now_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

fn block_md5_list(
    path: &Path,
    total_size: u64,
    on_progress: impl Fn(u64) -> bool,
) -> Result<(Vec<String>, String), String> {
    let mut file = fs::File::open(path).map_err(|err| format!("打开本体包失败：{err}"))?;
    let mut result = Vec::new();
    let mut hasher = Sha256::new();
    let mut remaining = total_size;
    let mut processed = 0u64;
    let mut buffer = vec![0u8; CHUNK_SIZE as usize];
    while remaining > 0 {
        let length = remaining.min(CHUNK_SIZE) as usize;
        file.read_exact(&mut buffer[..length])
            .map_err(|err| format!("读取本体包分片失败：{err}"))?;
        hasher.update(&buffer[..length]);
        result.push(md5_hex(&buffer[..length]));
        remaining -= length as u64;
        processed = processed.saturating_add(length as u64);
        if !on_progress(processed) {
            return Err("任务已取消".to_string());
        }
    }
    Ok((result, hex::encode(hasher.finalize())))
}

fn collect_directory_pages(
    directory: &str,
    read_page: &impl Fn(&str, usize) -> Result<Option<RemoteFilePage>, String>,
) -> Result<Option<Vec<RemoteFile>>, String> {
    let mut files = Vec::new();
    loop {
        let Some(page) = read_page(directory, files.len())? else {
            return if files.is_empty() {
                Ok(None)
            } else {
                Err("读取云端目录期间目录状态发生变化，请重试".into())
            };
        };
        if page.files.is_empty() && page.has_more {
            return Err("云端目录分页响应不完整".into());
        }
        let finished = !page.has_more;
        files.extend(page.files);
        if finished {
            return Ok(Some(files));
        }
    }
}

fn list_directory_if_exists(
    directory: &str,
    read_page: impl Fn(&str, usize) -> Result<Option<RemoteFilePage>, String>,
) -> Result<Option<Vec<RemoteFile>>, String> {
    if let Some(files) = collect_directory_pages(directory, &read_page)? {
        return Ok(Some(files));
    }
    let mut missing = directory.trim_end_matches('/');
    while let Some((parent, _)) = missing.rsplit_once('/') {
        let parent = if parent.is_empty() { "/" } else { parent };
        if let Some(files) = collect_directory_pages(parent, &read_page)? {
            return if files.iter().any(|file| file.path == missing) {
                Err("云端目录存在但无法读取，已停止操作以保护历史清单".into())
            } else {
                Ok(None)
            };
        }
        if parent == "/" {
            break;
        }
        missing = parent;
    }
    Err("无法确认云端目录是否存在，请检查授权或网络连接".into())
}

fn parse_file_list(
    value: serde_json::Value,
    limit: usize,
) -> Result<Option<RemoteFilePage>, String> {
    if value.get("errno").and_then(serde_json::Value::as_i64) == Some(-9) {
        return Ok(None);
    }
    let body: FileListResponse = parse_value(value, "读取百度网盘文件列表")?;
    let files = body
        .list
        .ok_or_else(|| "云端目录响应缺少文件列表".to_string())?;
    if files.iter().any(|file| file.path.is_empty()) {
        return Err("云端目录响应包含无效文件路径".into());
    }
    let has_more = body.has_more == Some(1) || (body.has_more.is_none() && files.len() == limit);
    Ok(Some(RemoteFilePage {
        files: files
            .into_iter()
            .map(|item| RemoteFile {
                path: item.path,
                fs_id: item.fs_id,
                size: item.size,
                md5: item.md5,
                is_dir: item.isdir != 0,
                server_mtime: item.server_mtime,
            })
            .collect(),
        has_more,
    }))
}

fn parse_value<T: for<'de> Deserialize<'de>>(
    value: serde_json::Value,
    operation: &str,
) -> Result<T, String> {
    if let Some(errno) = value
        .get("errno")
        .and_then(serde_json::Value::as_i64)
        .filter(|value| *value != 0)
    {
        let message = value
            .get("errmsg")
            .and_then(serde_json::Value::as_str)
            .or_else(|| value.get("error_msg").and_then(serde_json::Value::as_str))
            .unwrap_or("未知错误");
        return Err(format!("{operation}失败：{message} ({errno})"));
    }
    if let Some(error_code) = value
        .get("error_code")
        .and_then(serde_json::Value::as_i64)
        .filter(|value| *value != 0)
    {
        let message = value
            .get("error_description")
            .and_then(serde_json::Value::as_str)
            .or_else(|| value.get("error_msg").and_then(serde_json::Value::as_str))
            .unwrap_or("未知错误");
        return Err(format!("{operation}失败：{message} ({error_code})"));
    }
    serde_json::from_value(value).map_err(|err| format!("{operation}响应格式无效：{err}"))
}

fn md5_transform(state: &mut [u32; 4], block: &[u8; 64]) {
    let shifts = [7u32, 12, 17, 22, 5, 9, 14, 20, 4, 11, 16, 23, 6, 10, 15, 21];
    let constants = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613,
        0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193,
        0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d,
        0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122,
        0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa,
        0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244,
        0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb,
        0xeb86d391,
    ];
    let mut words = [0u32; 16];
    for (index, word) in words.iter_mut().enumerate() {
        *word = u32::from_le_bytes(block[index * 4..index * 4 + 4].try_into().unwrap());
    }
    let original = *state;
    let mut a = state[0];
    let mut b = state[1];
    let mut c = state[2];
    let mut d = state[3];
    for index in 0..64 {
        let (function, word_index, shift) = if index < 16 {
            ((b & c) | ((!b) & d), index, shifts[index % 4])
        } else if index < 32 {
            (
                (d & b) | ((!d) & c),
                (5 * index + 1) % 16,
                shifts[4 + index % 4],
            )
        } else if index < 48 {
            (b ^ c ^ d, (3 * index + 5) % 16, shifts[8 + index % 4])
        } else {
            (c ^ (b | (!d)), (7 * index) % 16, shifts[12 + index % 4])
        };
        let next = a
            .wrapping_add(function)
            .wrapping_add(constants[index])
            .wrapping_add(words[word_index])
            .rotate_left(shift);
        a = d;
        d = c;
        c = b;
        b = b.wrapping_add(next);
    }
    state[0] = original[0].wrapping_add(a);
    state[1] = original[1].wrapping_add(b);
    state[2] = original[2].wrapping_add(c);
    state[3] = original[3].wrapping_add(d);
}

fn md5_hex(input: &[u8]) -> String {
    let mut state = [0x67452301u32, 0xefcdab89, 0x98badcfe, 0x10325476];
    let bit_length = (input.len() as u64).saturating_mul(8);
    for chunk in input.chunks_exact(64) {
        md5_transform(&mut state, chunk.try_into().unwrap());
    }
    let rem = &input[(input.len() / 64) * 64..];
    let mut tail = [0u8; 128];
    tail[..rem.len()].copy_from_slice(rem);
    tail[rem.len()] = 0x80;
    if rem.len() < 56 {
        tail[56..64].copy_from_slice(&bit_length.to_le_bytes());
        md5_transform(&mut state, tail[..64].try_into().unwrap());
    } else {
        tail[120..128].copy_from_slice(&bit_length.to_le_bytes());
        md5_transform(&mut state, tail[..64].try_into().unwrap());
        md5_transform(&mut state, tail[64..128].try_into().unwrap());
    }
    state
        .iter()
        .flat_map(|word| word.to_le_bytes())
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{
        block_md5_list, download_temp_path, is_auth_failure, md5_hex, token_needs_refresh,
        BaiduNetdiskClient, BaiduToken, DownloadTempGuard, CHUNK_SIZE,
    };
    use sha2::{Digest, Sha256};
    use std::fs;
    use std::io::{self, Read};

    #[test]
    fn cloud_save_directory_errors_are_never_an_empty_list() {
        for value in [
            serde_json::json!({"errno": -6}),
            serde_json::json!({"errno": 111}),
            serde_json::json!({"errno": 0}),
            serde_json::json!({"errno": 0, "list": [{}]}),
        ] {
            assert!(super::parse_file_list(value, 1000).is_err());
        }
        assert!(
            super::parse_file_list(serde_json::json!({"errno": -9}), 1000)
                .unwrap()
                .is_none()
        );
        assert!(
            super::parse_file_list(serde_json::json!({"errno": 0, "list": []}), 1000)
                .unwrap()
                .unwrap()
                .files
                .is_empty()
        );
    }

    #[test]
    fn cloud_save_absence_is_confirmed_by_a_readable_parent() {
        let absent =
            super::list_directory_if_exists("/apps/GameSaver/saves/game", |directory, _| {
                Ok(if directory == "/apps/GameSaver" {
                    Some(super::RemoteFilePage {
                        files: Vec::new(),
                        has_more: false,
                    })
                } else {
                    None
                })
            });
        assert!(absent.unwrap().is_none());
        let inaccessible =
            super::list_directory_if_exists("/apps/GameSaver/saves/game", |directory, _| {
                Ok(if directory == "/apps/GameSaver/saves" {
                    Some(super::RemoteFilePage {
                        files: vec![super::RemoteFile {
                            path: "/apps/GameSaver/saves/game".into(),
                            fs_id: 1,
                            size: 0,
                            is_dir: true,
                            md5: None,
                            server_mtime: None,
                        }],
                        has_more: false,
                    })
                } else {
                    None
                })
            });
        assert!(inaccessible.is_err());
        assert!(
            super::list_directory_if_exists("/apps/GameSaver/saves/game", |_, _| Ok(None)).is_err()
        );
        assert!(
            super::list_directory_if_exists("/apps/GameSaver/saves/game", |_, _| Err(
                "network error".into()
            ))
            .is_err()
        );
    }

    #[test]
    fn cloud_save_directory_reads_all_pages_even_without_has_more_flag() {
        let page = super::parse_file_list(
            serde_json::json!({"errno": 0, "list": [{"path": "/test/file"}]}),
            1,
        )
        .unwrap()
        .unwrap();
        assert!(page.has_more);
        let calls = std::cell::Cell::new(0);
        let files = super::list_directory_if_exists("/test", |_, start| {
            calls.set(calls.get() + 1);
            Ok(Some(super::RemoteFilePage {
                files: if start == 0 {
                    page.files.clone()
                } else {
                    Vec::new()
                },
                has_more: start == 0,
            }))
        })
        .unwrap()
        .unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(calls.get(), 2);
        assert!(
            super::collect_directory_pages("/test", &|_, _| Ok(Some(super::RemoteFilePage {
                files: Vec::new(),
                has_more: true
            })))
            .is_err()
        );
    }

    /// token 夹具：一个临时「AppData」目录，随作用域自动清理。
    ///
    /// 清理挂在 `Drop` 上（同 `crate::test_support::TempWorkspace`）：此前靠测试末尾
    /// `remove_dir_all`，`assert!` 一失败就执行不到，`%TEMP%` 下会攒下 `gamesaver-token-test-*`。
    struct TokenWorkspace {
        workspace: crate::test_support::TempWorkspace,
    }

    impl TokenWorkspace {
        fn new() -> Self {
            let workspace = crate::test_support::TempWorkspace::new("token-test");
            fs::create_dir_all(workspace.join("app-data")).expect("create temp token dir");
            Self { workspace }
        }

        /// 交给 `BaiduNetdiskClient::from_parts` 的 AppData 目录（它收 `PathBuf`）。
        fn app_data(&self) -> std::path::PathBuf {
            self.workspace.join("app-data")
        }
    }

    fn token(access: &str, expires_at: Option<u64>) -> BaiduToken {
        BaiduToken {
            access_token: access.to_string(),
            expires_at,
            refresh_token: Some("refresh".to_string()),
        }
    }

    /// 临时名必须唯一、同目录，且不吞掉目标原有的扩展名。
    ///
    /// 此前是 `target_path.with_extension("download.tmp")`：同一个目标必然推出同一个
    /// 临时名，并发或重入下载同一目标时两边往同一个文件里写、互相截断；`with_extension`
    /// 还会把 `...v1.0.7.zip` 的扩展名替换成 `.download.tmp`。
    #[test]
    fn download_temp_paths_are_unique_and_keep_the_target_extension() {
        let workspace = crate::test_support::TempWorkspace::new("baidu-download-temp");
        let target = workspace.join("pkg").join("game.v1.0.7.zip");

        let first = download_temp_path(&target);
        let second = download_temp_path(&target);

        assert_ne!(first, second, "同一目标的两次下载不能拿到同一个临时名");
        assert_eq!(
            first.parent(),
            target.parent(),
            "临时文件必须与目标同目录，否则最后一步会退化成跨卷复制"
        );
        let name = first
            .file_name()
            .expect("临时文件应当有文件名")
            .to_string_lossy()
            .to_string();
        assert!(
            name.starts_with("game.v1.0.7.zip."),
            "临时名应当保留目标原名：{name}"
        );
        assert!(
            name.ends_with(".download-tmp"),
            "临时名应当以 .download-tmp 结尾：{name}"
        );
    }

    /// 未提交的下载失败后，守卫必须把临时文件删掉 —— 这是原先漏得最狠的一条路径
    /// （读取失败用了 `?` 直接返回，没有清理），而失败的下载正好会被反复重试。
    #[test]
    fn download_temp_guard_removes_the_file_on_failure() {
        let workspace = crate::test_support::TempWorkspace::new("baidu-guard-armed");
        let path = workspace.join("partial.download-tmp");
        fs::write(&path, b"half").expect("write partial download");
        assert!(path.is_file());

        drop(DownloadTempGuard {
            path: Some(path.clone()),
        });

        assert!(!path.exists(), "未提交的临时文件必须被清掉");
    }

    /// 已 rename 成目标路径的下载绝不能被守卫删掉 —— 写错这里会把刚下好的成品删了，
    /// 而调用方看到的是「下载成功但文件不存在」。
    #[test]
    fn download_temp_guard_keeps_a_committed_file() {
        let workspace = crate::test_support::TempWorkspace::new("baidu-guard-disarmed");
        let path = workspace.join("committed.download-tmp");
        fs::write(&path, b"complete").expect("write committed download");
        let mut guard = DownloadTempGuard {
            path: Some(path.clone()),
        };

        // 模拟 rename 成功后的 disarm。
        guard.disarm();
        drop(guard);

        assert!(path.is_file(), "已提交的文件不该被守卫删除");
    }

    #[test]
    fn download_read_failure_after_partial_write_keeps_existing_target() {
        struct BrokenStream;

        impl Read for BrokenStream {
            fn read(&mut self, _buffer: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::new(io::ErrorKind::ConnectionReset, "connection lost"))
            }
        }

        let workspace = crate::test_support::TempWorkspace::new("download-interrupted");
        let target = workspace.join("body.zip");
        fs::write(&target, b"previous package").unwrap();
        let stream = b"partial".as_slice().chain(BrokenStream);

        let error = BaiduNetdiskClient::write_download(stream, 14, &target, |_, _| true)
            .expect_err("read failure");

        assert!(error.contains("connection lost"));
        assert_eq!(fs::read(&target).unwrap(), b"previous package");
        assert_eq!(fs::read_dir(workspace.to_path_buf()).unwrap().count(), 1);
    }

    #[test]
    fn download_size_mismatch_never_publishes_a_zip() {
        for expected_size in [3, 8] {
            let workspace = crate::test_support::TempWorkspace::new("download-wrong-size");
            let target = workspace.join("body.zip");
            let error = BaiduNetdiskClient::write_download(
                b"12345".as_slice(),
                expected_size,
                &target,
                |_, _| true,
            )
            .expect_err("incorrect size");
            assert!(error.contains("本体包下载大小不匹配"));
            assert_eq!(fs::read_dir(workspace.to_path_buf()).unwrap().count(), 0);
        }
    }

    #[test]
    fn cancelled_download_cleans_up_and_does_not_publish_a_zip() {
        let workspace = crate::test_support::TempWorkspace::new("download-cancelled");
        let target = workspace.join("body.zip");
        let error = BaiduNetdiskClient::write_download(b"data".as_slice(), 4, &target, |_, _| false)
            .expect_err("cancelled");
        assert_eq!(error, "任务已取消");
        assert_eq!(fs::read_dir(workspace.to_path_buf()).unwrap().count(), 0);
    }

    #[test]
    fn complete_download_publishes_the_zip_and_returns_its_sha256() {
        let workspace = crate::test_support::TempWorkspace::new("download-complete");
        let target = workspace.join("body.zip");
        let bytes = b"complete ZIP payload";
        let hash = BaiduNetdiskClient::write_download(
            bytes.as_slice(),
            bytes.len() as u64,
            &target,
            |progress, _| {
                assert_eq!(target.is_file(), progress == 100);
                true
            },
        )
        .expect("write complete download");
        assert_eq!(fs::read(&target).unwrap(), bytes);
        assert_eq!(hash, hex::encode(Sha256::digest(bytes)));
        assert_eq!(fs::read_dir(workspace.to_path_buf()).unwrap().count(), 1);
    }

    #[test]
    fn auth_failure_detection_covers_http_and_errno() {
        let ok = reqwest::StatusCode::OK;
        for errno in [-6i64, 110, 111] {
            assert!(
                is_auth_failure(ok, &serde_json::json!({ "errno": errno })),
                "errno {errno} 应判为鉴权失败"
            );
            assert!(is_auth_failure(
                ok,
                &serde_json::json!({ "error_code": errno })
            ));
        }
        for error in ["invalid_token", "expired_token"] {
            assert!(
                is_auth_failure(ok, &serde_json::json!({ "error": error })),
                "{error} 应判为鉴权失败"
            );
        }
        assert!(is_auth_failure(
            reqwest::StatusCode::UNAUTHORIZED,
            &serde_json::json!({ "errno": 0 })
        ));
        // 普通业务错误不应触发刷新重放。
        assert!(!is_auth_failure(ok, &serde_json::json!({ "errno": 0 })));
        assert!(!is_auth_failure(ok, &serde_json::json!({ "errno": -9 })));
        assert!(!is_auth_failure(ok, &serde_json::json!({})));
    }

    #[test]
    fn refresh_without_credentials_reports_unavailable() {
        let workspace = TokenWorkspace::new();
        let client = BaiduNetdiskClient::from_parts(
            token("stale", Some(super::now_millis().saturating_sub(1))),
            workspace.app_data(),
            None,
            super::BaiduEndpoints::default(),
        )
        .expect("client");
        assert!(
            !client.refresh_token(Some("stale")).expect("refresh call"),
            "没有凭据且磁盘无更新时应报告无法刷新"
        );
    }

    #[test]
    fn refresh_picks_up_token_from_the_same_authorization() {
        let workspace = TokenWorkspace::new();
        let stale = token(
            "stale-token",
            Some(super::now_millis().saturating_add(3_600_000)),
        );
        BaiduNetdiskClient::save_token(&workspace.app_data(), stale).expect("seed token");
        let client = BaiduNetdiskClient::load_from_app_data(&workspace.app_data()).expect("client");
        super::BaiduTokenRepository::update(&workspace.app_data(), |current| {
            let mut current = current.unwrap();
            current.token = Some(token(
                "fresh-token",
                Some(super::now_millis().saturating_add(3_600_000)),
            ));
            Ok(current)
        })
        .expect("write refreshed token");

        assert!(client
            .refresh_token(Some("stale-token"))
            .expect("refresh call"));
        assert_eq!(client.access_token().expect("access token"), "fresh-token");
    }

    fn configured_client(workspace: &TokenWorkspace, refresh: bool) -> BaiduNetdiskClient {
        use crate::services::baidu_auth_service::BaiduAuthService;
        let app = workspace.app_data();
        BaiduAuthService::save_config(&app, "fake-app", "fake-secret").unwrap();
        let request = BaiduAuthService::begin_authorization(&app).unwrap();
        let mut initial = token("initial-token", Some(super::now_millis() + 3_600_000));
        if !refresh {
            initial.refresh_token = None;
        }
        BaiduAuthService::commit_authorization(&app, &request, initial).unwrap();
        BaiduNetdiskClient::load_configured(&app).unwrap()
    }

    fn replace_authorization(workspace: &TokenWorkspace) {
        use crate::services::baidu_auth_service::BaiduAuthService;
        let app = workspace.app_data();
        let request = BaiduAuthService::begin_authorization(&app).unwrap();
        BaiduAuthService::commit_authorization(
            &app,
            &request,
            token("other-account", Some(super::now_millis() + 3_600_000)),
        )
        .unwrap();
    }

    #[test]
    fn configured_loader_supplies_refresh_credentials() {
        let workspace = TokenWorkspace::new();
        let client = configured_client(&workspace, true);
        assert!(client.refresh_context.is_some());
        assert!(client.authorization_revision.is_some());
        assert!(client.configuration_id.is_some());
    }

    #[test]
    fn reauthorization_stops_existing_clients_without_adopting_another_account() {
        let workspace = TokenWorkspace::new();
        let client = configured_client(&workspace, true);
        replace_authorization(&workspace);
        assert_eq!(
            client.access_token().unwrap_err(),
            super::AUTHORIZATION_CHANGED
        );
        let calls = std::sync::atomic::AtomicUsize::new(0);
        let result = client.refresh_token_with(Some("initial-token"), |_| {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(token("must-not-be-used", None))
        });
        assert!(result.is_err());
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    #[test]
    fn credentials_change_invalidates_the_client_and_reports_unauthorized() {
        let workspace = TokenWorkspace::new();
        let client = configured_client(&workspace, true);
        crate::services::baidu_auth_service::BaiduAuthService::save_config(
            &workspace.app_data(),
            "different-app",
            "different-secret",
        )
        .unwrap();
        assert!(client.access_token().is_err());
        assert!(!BaiduNetdiskClient::connection_status(&workspace.app_data()).authorized);
        assert!(BaiduNetdiskClient::load_configured(&workspace.app_data()).is_err());
    }

    #[test]
    fn concurrent_failures_for_one_token_refresh_exactly_once() {
        let workspace = TokenWorkspace::new();
        let client = configured_client(&workspace, true);
        let before = client.authorization_revision.clone();
        let barrier = std::sync::Barrier::new(2);
        let calls = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _index in 0..2 {
                let client = &client;
                let barrier = &barrier;
                let calls = &calls;
                scope.spawn(move || {
                    let rejected = client.access_token().unwrap();
                    barrier.wait();
                    assert!(client
                        .refresh_token_with(Some(&rejected), |_| {
                            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                            Ok(token(
                                "refreshed-token",
                                Some(super::now_millis() + 3_600_000),
                            ))
                        })
                        .unwrap());
                });
            }
        });
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(client.access_token().unwrap(), "refreshed-token");
        assert_eq!(client.authorization_revision, before);
    }

    #[test]
    fn late_refresh_cannot_overwrite_a_new_authorization() {
        let workspace = TokenWorkspace::new();
        let client = configured_client(&workspace, true);
        let result = client.refresh_token_with(Some("initial-token"), |_| {
            replace_authorization(&workspace);
            Ok(token("late-refresh", Some(super::now_millis() + 3_600_000)))
        });
        assert_eq!(result.unwrap_err(), super::AUTHORIZATION_CHANGED);
        assert_eq!(
            BaiduNetdiskClient::load_configured(&workspace.app_data())
                .unwrap()
                .access_token()
                .unwrap(),
            "other-account"
        );
    }

    #[test]
    fn expired_disk_replacement_is_not_reported_as_successfully_refreshed() {
        let workspace = TokenWorkspace::new();
        let client = configured_client(&workspace, true);
        super::BaiduTokenRepository::update(&workspace.app_data(), |current| {
            let mut current = current.unwrap();
            current.token = Some(token("expired-replacement", Some(1)));
            Ok(current)
        })
        .unwrap();
        let mut called = false;
        assert!(client
            .refresh_token_with(Some("initial-token"), |_| {
                called = true;
                Ok(token(
                    "valid-replacement",
                    Some(super::now_millis() + 3_600_000),
                ))
            })
            .unwrap());
        assert!(called);
        assert!(!client.access_token_expired());
    }

    #[test]
    fn failed_or_invalid_refresh_preserves_existing_authorization() {
        let workspace = TokenWorkspace::new();
        let client = configured_client(&workspace, true);
        let error = client
            .refresh_token_with(Some("initial-token"), |_| {
                Err("网络连接超时，请稍后重试".into())
            })
            .unwrap_err();
        assert!(!super::authorization_required(&error));
        assert!(client
            .refresh_token_with(Some("initial-token"), |_| Ok(token("invalid", Some(1))))
            .is_err());
        assert_eq!(client.access_token().unwrap(), "initial-token");
    }

    fn response_server(
        responses: Vec<(u16, &'static str)>,
    ) -> (String, std::thread::JoinHandle<()>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = format!("http://{}/probe", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            for (status, body) in responses {
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
                let mut socket = loop {
                    match listener.accept() {
                        Ok((socket, _)) => break socket,
                        Err(error)
                            if error.kind() == std::io::ErrorKind::WouldBlock
                                && std::time::Instant::now() < deadline =>
                        {
                            std::thread::sleep(std::time::Duration::from_millis(5))
                        }
                        Err(error) => panic!("loopback server accept failed: {error}"),
                    }
                };
                socket.set_nonblocking(false).unwrap();
                socket
                    .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                    .unwrap();
                let mut request = [0u8; 4096];
                socket.read(&mut request).unwrap();
                write!(socket, "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
        });
        (address, server)
    }

    #[test]
    fn a_replaced_authorization_stops_json_and_raw_requests_before_sending() {
        let workspace = TokenWorkspace::new();
        let client = configured_client(&workspace, true);
        replace_authorization(&workspace);
        let mut calls = 0;
        let json_error = client
            .request_json_value(
                |http, _| {
                    calls += 1;
                    http.get("http://127.0.0.1:9/must-not-send").send()
                },
                "probe",
            )
            .unwrap_err();
        let raw_error = client
            .send_raw(
                |http, _| {
                    calls += 1;
                    http.get("http://127.0.0.1:9/must-not-send").send()
                },
                "probe",
            )
            .unwrap_err();
        assert_eq!(calls, 0);
        assert_eq!(json_error, super::AUTHORIZATION_CHANGED);
        assert_eq!(raw_error, super::AUTHORIZATION_CHANGED);
    }

    #[test]
    fn an_in_flight_response_is_rejected_after_reauthorization() {
        let workspace = TokenWorkspace::new();
        let client = configured_client(&workspace, true);
        let (url, server) = response_server(vec![(200, r#"{"errno":0}"#)]);
        let result = client.request_json_value(
            |http, _| {
                let response = http.get(&url).send();
                replace_authorization(&workspace);
                response
            },
            "probe",
        );
        server.join().unwrap();
        assert_eq!(result.unwrap_err(), super::AUTHORIZATION_CHANGED);
    }

    #[test]
    fn numeric_auth_error_preserves_the_missing_refresh_token_diagnostic() {
        let workspace = TokenWorkspace::new();
        let client = configured_client(&workspace, false);
        let (url, server) =
            response_server(vec![(200, r#"{"error_code":111,"error_msg":"expired"}"#)]);
        let error = client
            .request_json_value(|http, _| http.get(&url).send(), "probe")
            .unwrap_err();
        server.join().unwrap();
        assert!(error.contains("没有 refresh token"));
        assert!(error.contains("重新授权"));
    }

    #[test]
    fn non_json_unauthorized_response_replays_once_using_the_refreshed_session() {
        let workspace = TokenWorkspace::new();
        let client = configured_client(&workspace, true);
        let (url, server) = response_server(vec![(401, "not-json"), (200, r#"{"errno":0}"#)]);
        let mut calls = 0;
        let result = client
            .request_json_value(
                |http, access| {
                    calls += 1;
                    let response = http.get(&url).send();
                    if calls == 1 {
                        assert_eq!(access, "initial-token");
                        client
                            .commit_refreshed_token(
                                access,
                                token("refreshed-token", Some(super::now_millis() + 3_600_000)),
                            )
                            .unwrap();
                    } else {
                        assert_eq!(access, "refreshed-token");
                    }
                    response
                },
                "probe",
            )
            .unwrap();
        server.join().unwrap();
        assert_eq!(calls, 2);
        assert_eq!(result["errno"], 0);
    }

    #[test]
    fn raw_download_keeps_the_actionable_refresh_error() {
        let workspace = TokenWorkspace::new();
        let client = configured_client(&workspace, false);
        let (url, server) = response_server(vec![(401, "not-json")]);
        let error = client
            .send_raw(|http, _| http.get(&url).send(), "download")
            .unwrap_err();
        server.join().unwrap();
        assert!(error.contains("没有 refresh token"));
    }

    #[test]
    fn second_unauthorized_response_does_not_start_a_third_request() {
        let workspace = TokenWorkspace::new();
        let client = configured_client(&workspace, true);
        let (url, server) = response_server(vec![(401, "not-json"), (401, "still-not-json")]);
        let mut calls = 0;
        let result = client.request_json_value(
            |http, access| {
                calls += 1;
                let response = http.get(&url).send();
                if calls == 1 {
                    client
                        .commit_refreshed_token(
                            access,
                            token("refreshed", Some(super::now_millis() + 3_600_000)),
                        )
                        .unwrap();
                }
                response
            },
            "probe",
        );
        server.join().unwrap();
        assert_eq!(calls, 2);
        assert!(result.unwrap_err().contains("仍然无效"));
    }

    #[test]
    fn client_requires_access_token() {
        let result = BaiduNetdiskClient::new(super::BaiduToken {
            access_token: String::new(),
            expires_at: None,
            refresh_token: None,
        });
        assert!(result.is_err());
    }

    #[test]
    fn md5_matches_known_vectors() {
        assert_eq!(md5_hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5_hex(b"a"), "0cc175b9c0f1b6a831c399e269772661");
        assert_eq!(md5_hex(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(
            md5_hex(b"message digest"),
            "f96b697d7cb7938d525a2f31aaf161d0"
        );
        assert_eq!(
            md5_hex(b"abcdefghijklmnopqrstuvwxyz"),
            "c3fcd3d76192e4007dfb496cca67e13b"
        );
        assert_eq!(
            md5_hex(b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789"),
            "d174ab98d277d9f5a5611c2c9f419d9f"
        );
        assert_eq!(
            md5_hex(
                b"12345678901234567890123456789012345678901234567890123456789012345678901234567890"
            ),
            "57edf4a22be3c955ac49da2e2107b67a"
        );
        assert_eq!(md5_hex(b"GameSaver"), "f28205fc3f14a3b8bfa43c894db2a24b");
    }

    #[test]
    fn block_md5_list_returns_sha256_and_boundary_md5s() {
        let workspace = crate::test_support::TempWorkspace::new("baidu-block-checksums");
        let path = workspace.join("package.zip");
        let data = (0..(CHUNK_SIZE as usize + 17))
            .map(|index| (index % 251) as u8)
            .collect::<Vec<_>>();
        fs::write(&path, &data).expect("write checksum fixture");

        let (blocks, sha256) =
            block_md5_list(&path, data.len() as u64, |_| true).expect("calculate block checksums");
        let mut hasher = Sha256::new();
        hasher.update(&data);

        assert_eq!(blocks.len(), 2, "4MB 边界后应产生第二个分片");
        assert_eq!(blocks[0], md5_hex(&data[..CHUNK_SIZE as usize]));
        assert_eq!(blocks[1], md5_hex(&data[CHUNK_SIZE as usize..]));
        assert_eq!(sha256, hex::encode(hasher.finalize()));
    }

    #[test]
    fn token_refresh_window_is_five_minutes() {
        let now = super::now_millis();
        assert!(!token_needs_refresh(Some(
            now.saturating_add(5 * 60 * 1000 + 1)
        )));
        assert!(token_needs_refresh(Some(
            now.saturating_add(5 * 60 * 1000 - 1)
        )));
        assert!(token_needs_refresh(Some(now.saturating_sub(1))));
        assert!(!token_needs_refresh(None));
    }

    #[test]
    fn token_accepts_legacy_and_current_field_names() {
        let token = serde_json::from_str::<BaiduToken>(
            r#"{"accessToken":"access","expiresAt":123,"refreshToken":"refresh"}"#,
        )
        .expect("legacy token fields should deserialize");
        assert_eq!(token.access_token, "access");
        assert_eq!(token.expires_at, Some(123));
        assert_eq!(token.refresh_token.as_deref(), Some("refresh"));

        let token = serde_json::from_str::<BaiduToken>(
            r#"{"access_token":"access","expires_at":123,"refresh_token":"refresh"}"#,
        )
        .expect("current token fields should deserialize");
        assert_eq!(token.access_token, "access");
        assert_eq!(token.expires_at, Some(123));
        assert_eq!(token.refresh_token.as_deref(), Some("refresh"));
    }

    /// 百度把 token 放在查询串里，`reqwest::Error` 默认会带上完整 URL，
    /// 于是「命令返回值 → 前端 → 日志」这条路会把凭据写进磁盘。
    /// 这里用一个必然失败的本机地址证明错误文本里已经没有 URL。
    #[test]
    fn network_errors_never_carry_the_url_that_holds_the_token() {
        let client = BaiduNetdiskClient::new(token("secret-access-token", None)).expect("client");
        let error = match client.send_with_retry(
            |client, _token| {
                client
                    .get("http://127.0.0.1:1/rest/2.0/xpan/file?method=list&access_token=LEAKED-TOKEN")
                    .send()
            },
            "unused-token",
            "测试请求",
        ) {
            Ok(_) => panic!("连接 127.0.0.1:1 不应成功"),
            Err(error) => error,
        };
        assert!(
            error.starts_with("测试请求失败："),
            "错误文本应保留操作名：{error}"
        );
        assert!(
            !error.contains("LEAKED-TOKEN"),
            "错误文本不应带出查询串中的凭据：{error}"
        );
        assert!(
            !error.contains("127.0.0.1"),
            "错误文本不应带出请求 URL：{error}"
        );
    }

    #[test]
    fn created_file_response_parses_mtime_and_server_mtime() {
        let from_mtime: super::CreatedFileResponse = serde_json::from_str(
            r#"{"fs_id":101,"size":512,"md5":"abc","mtime":1700000123}"#,
        )
        .expect("parse create response with mtime");
        assert_eq!(from_mtime.server_mtime.or(from_mtime.mtime), Some(1700000123));

        let prefer_server_mtime: super::CreatedFileResponse = serde_json::from_str(
            r#"{"fs_id":102,"size":512,"mtime":1700000123,"server_mtime":1700000456}"#,
        )
        .expect("parse create response with server_mtime");
        assert_eq!(
            prefer_server_mtime.server_mtime.or(prefer_server_mtime.mtime),
            Some(1700000456)
        );
    }

    #[test]
    fn upload_host_pool_normalizes_deduplicates_and_rotates_on_low_speed_with_cooldown() {
        let located = super::LocateResponse {
            servers: Some(vec![
                super::UploadServer {
                    server: Some(" https://c3.pcs.baidu.com/ ".into()),
                },
                super::UploadServer {
                    server: Some("c3.pcs.baidu.com".into()),
                },
                super::UploadServer {
                    server: Some("".into()),
                },
            ]),
            bak_servers: Some(vec![super::UploadServer {
                server: Some("d.pcs.baidu.com".into()),
            }]),
            host: Some("https://e.pcs.baidu.com".into()),
        };
        let pool = super::UploadHostPool::from_locate(located).expect("valid host pool");
        assert_eq!(pool.len(), 3);
        assert_eq!(pool.current(), (0, "https://c3.pcs.baidu.com".to_string()));
        assert_eq!(pool.host_at(1), "https://d.pcs.baidu.com");
        assert_eq!(pool.host_at(2), "https://e.pcs.baidu.com");

        let t0 = std::time::Instant::now();
        // 小尾片（< 1 MiB）耗时再长也不误判为低速
        assert!(pool
            .record_chunk_result(0, 64 * 1024, std::time::Duration::from_secs(30), t0)
            .is_none());
        // 1 次慢分片（4 MiB / 40s ≈ 102 KiB/s）尚不切换，需要连续 2 次
        assert!(pool
            .record_chunk_result(
                0,
                4 * 1024 * 1024,
                std::time::Duration::from_secs(40),
                t0 + std::time::Duration::from_secs(1)
            )
            .is_none());
        // 中间插入 1 次正常分片（4 MiB / 1s = 4 MiB/s）会重置连续低速计数
        assert!(pool
            .record_chunk_result(
                0,
                4 * 1024 * 1024,
                std::time::Duration::from_secs(1),
                t0 + std::time::Duration::from_secs(2)
            )
            .is_none());
        // 连续 2 次慢分片触发切换到备用节点 2
        assert!(pool
            .record_chunk_result(
                0,
                4 * 1024 * 1024,
                std::time::Duration::from_secs(40),
                t0 + std::time::Duration::from_secs(3)
            )
            .is_none());
        let switched = pool.record_chunk_result(
            0,
            4 * 1024 * 1024,
            std::time::Duration::from_secs(40),
            t0 + std::time::Duration::from_secs(4),
        );
        assert_eq!(switched, Some((1, "https://d.pcs.baidu.com".to_string())));
        assert_eq!(pool.current().0, 1);

        // 冷却期（10s）内即使连续慢分片也不会立刻再次乱切
        assert!(pool
            .record_chunk_result(
                1,
                4 * 1024 * 1024,
                std::time::Duration::from_secs(40),
                t0 + std::time::Duration::from_secs(6)
            )
            .is_none());
        assert!(pool
            .record_chunk_result(
                1,
                4 * 1024 * 1024,
                std::time::Duration::from_secs(40),
                t0 + std::time::Duration::from_secs(8)
            )
            .is_none());
        // 冷却期过后再次慢分片，成功切到节点 3
        let switched_again = pool.record_chunk_result(
            1,
            4 * 1024 * 1024,
            std::time::Duration::from_secs(40),
            t0 + std::time::Duration::from_secs(15),
        );
        assert_eq!(
            switched_again,
            Some((2, "https://e.pcs.baidu.com".to_string()))
        );
    }

    #[test]
    fn run_with_host_failover_switches_immediately_promotes_healthy_host_and_stops_on_auth_error() {
        let located = super::LocateResponse {
            servers: Some(vec![
                super::UploadServer {
                    server: Some("https://primary.pcs.baidu.com".into()),
                },
                super::UploadServer {
                    server: Some("https://backup.pcs.baidu.com".into()),
                },
            ]),
            bak_servers: None,
            host: None,
        };
        let pool = super::UploadHostPool::from_locate(located).unwrap();
        let mut tried = Vec::new();
        let ok = super::run_with_host_failover(
            &pool,
            1024,
            || false,
            |_| {},
            |idx, host| {
                tried.push((idx, host.to_string()));
                if idx == 0 {
                    Err("timeout".into())
                } else {
                    Ok("uploaded")
                }
            },
        )
        .expect("should succeed on backup host");
        assert_eq!(ok, "uploaded");
        assert_eq!(
            tried,
            vec![
                (0, "https://primary.pcs.baidu.com".to_string()),
                (1, "https://backup.pcs.baidu.com".to_string()),
            ]
        );
        // 备用节点成功后被提升为当前活跃节点，后续分片直接走健康节点
        assert_eq!(pool.current().0, 1);

        // 鉴权失效错误不得在多个节点间无意义重试
        let mut auth_attempts = 0;
        let auth_err = super::run_with_host_failover::<()>(
            &pool,
            1024,
            || false,
            |_| {},
            |_, _| {
                auth_attempts += 1;
                Err("授权已失效，请重新授权".into())
            },
        )
        .unwrap_err();
        assert!(auth_err.contains("重新授权"));
        assert_eq!(auth_attempts, 1);

        // 单节点池仍保持 MAX_REQUEST_ATTEMPTS 次重试
        let single_pool = super::UploadHostPool::from_locate(super::LocateResponse {
            servers: Some(vec![super::UploadServer {
                server: Some("https://only.pcs.baidu.com".into()),
            }]),
            bak_servers: None,
            host: None,
        })
        .unwrap();
        let mut single_attempts = 0;
        assert!(super::run_with_host_failover::<()>(
            &single_pool,
            1024,
            || false,
            |_| {},
            |_, _| {
                single_attempts += 1;
                Err("transient".into())
            },
        )
        .is_err());
        assert_eq!(single_attempts, super::MAX_REQUEST_ATTEMPTS);
    }

    #[test]
    fn upload_speed_tracker_computes_sliding_window_and_drops_on_stall() {
        let t0 = std::time::Instant::now();
        let mut tracker = super::UploadSpeedTracker::new(t0);
        assert!(tracker
            .sample(512 * 1024, t0 + std::time::Duration::from_millis(50))
            .is_none());

        // 1 秒发了 4 MiB -> 约 4 MiB/s
        let fast = tracker
            .sample(4 * 1024 * 1024, t0 + std::time::Duration::from_secs(1))
            .expect("speed available after 1s");
        assert!((fast - 4.0 * 1024.0 * 1024.0).abs() < 1024.0);

        // 接着 5 秒卡住完全没发新字节 -> 滑动窗口滑过后速率自然降为 0 B/s
        let _ = tracker.sample(4 * 1024 * 1024, t0 + std::time::Duration::from_secs(2));
        let _ = tracker.sample(4 * 1024 * 1024, t0 + std::time::Duration::from_secs(4));
        let stalled = tracker
            .sample(4 * 1024 * 1024, t0 + std::time::Duration::from_secs(7))
            .expect("stalled speed");
        assert!(stalled < 1.0, "expected near-zero speed on stall, got {stalled}");
    }

    #[test]
    fn progress_reader_tracks_bytes_and_interrupts_when_aborted() {
        let uploaded = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let aborted = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut reader = super::ProgressReader::new(
            std::io::Cursor::new(vec![1u8; 32]),
            uploaded.clone(),
            aborted.clone(),
        );
        let mut buf = [0u8; 10];
        let n = reader.read(&mut buf).expect("first read");
        assert_eq!(n, 10);
        assert_eq!(uploaded.load(std::sync::atomic::Ordering::Relaxed), 10);

        aborted.store(true, std::sync::atomic::Ordering::Relaxed);
        let err = reader.read(&mut buf).expect_err("should abort immediately");
        assert_eq!(err.kind(), std::io::ErrorKind::Interrupted);
        assert_eq!(uploaded.load(std::sync::atomic::Ordering::Relaxed), 10);
    }

    #[test]
    fn format_upload_progress_message_shows_speed_and_backup_node() {
        assert_eq!(
            super::format_upload_progress_message(10, 100, Some(7.25 * 1024.0 * 1024.0), 0, 3),
            "正在上传本体包分片 10/100 · 7.25 MB/s"
        );
        assert_eq!(
            super::format_upload_progress_message(1266, 1280, Some(16.4 * 1024.0), 1, 3),
            "正在上传本体包分片 1266/1280 · 16.4 KB/s · 备用节点 2/3"
        );
        assert_eq!(
            super::format_upload_progress_message(1, 1, None, 0, 1),
            "正在上传本体包分片 1/1"
        );
    }
}
