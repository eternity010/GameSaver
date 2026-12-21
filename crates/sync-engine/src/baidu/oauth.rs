use crate::error::SyncError;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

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

pub(super) fn now_unix_sec() -> i64 {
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
        return Err(SyncError::AuthFailed(
            "百度 AppKey 和 SecretKey 不能为空".into(),
        ));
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
        return Err(SyncError::AuthFailed(format!(
            "百度授权失败：{desc} ({err})"
        )));
    }
    if !status.is_success() {
        return Err(SyncError::AuthFailed(format!(
            "百度授权返回异常状态：HTTP {status}"
        )));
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
