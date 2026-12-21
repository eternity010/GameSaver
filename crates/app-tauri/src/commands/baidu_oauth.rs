use crate::error::AppErrorPayload;
use gamesaver_sync_engine::{
    build_baidu_authorize_url, exchange_baidu_oauth_code, BaiduOAuthToken,
    DEFAULT_BAIDU_OAUTH_BASE, DEFAULT_BAIDU_REDIRECT_URI,
};
use tauri::AppHandle;

#[tauri::command]
pub async fn sync_baidu_oauth_authorize(
    app: AppHandle,
    app_key: String,
    secret_key: String,
    redirect_uri: Option<String>,
) -> Result<BaiduOAuthToken, AppErrorPayload> {
    use tauri_plugin_opener::OpenerExt;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let ak = app_key.trim().to_string();
    let sk = secret_key.trim().to_string();
    if ak.is_empty() || sk.is_empty() {
        return Err(AppErrorPayload::validation("百度 AppKey 和 SecretKey 不能为空"));
    }
    let redirect = redirect_uri
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_BAIDU_REDIRECT_URI)
        .to_string();

    let (bind_addr, expected_path) = parse_loopback_redirect(&redirect)?;
    let listener = tokio::net::TcpListener::bind(&bind_addr)
        .await
        .map_err(|e| {
            AppErrorPayload::new(
                "OAUTH_PORT_BUSY",
                format!("无法监听本地回调地址 {bind_addr}（{e}），请关闭占用端口的程序或改用 oob 手动授权码"),
                true,
                None,
            )
        })?;

    let auth_url = build_baidu_authorize_url(&ak, &redirect)?;
    app.opener()
        .open_url(&auth_url, None::<&str>)
        .map_err(|e| AppErrorPayload::internal(format!("打开系统浏览器失败：{e}")))?;

    let code = tokio::time::timeout(std::time::Duration::from_secs(180), async {
        loop {
            let (mut sock, _) = listener
                .accept()
                .await
                .map_err(|e| AppErrorPayload::internal(format!("监听 OAuth 回调失败：{e}")))?;
            let mut buf = [0u8; 4096];
            let n = sock.read(&mut buf).await.unwrap_or(0);
            if n == 0 {
                continue;
            }
            let req = String::from_utf8_lossy(&buf[..n]);
            let first_line = req.lines().next().unwrap_or("");
            let target = first_line.split_whitespace().nth(1).unwrap_or("");
            let (path, qs) = target.split_once('?').unwrap_or((target, ""));
            if path != expected_path {
                let _ = sock
                    .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    .await;
                continue;
            }

            let mut code_opt: Option<String> = None;
            let mut err_opt: Option<String> = None;
            for pair in qs.split('&') {
                if let Some((k, v)) = pair.split_once('=') {
                    if k == "code" {
                        code_opt = Some(percent_decode(v));
                    } else if k == "error" || k == "error_description" {
                        err_opt = Some(percent_decode(v));
                    }
                }
            }

            let html = if code_opt.is_some() {
                "<!doctype html><html lang=\"zh-CN\"><meta charset=\"utf-8\"><title>GameSaver 授权成功</title><body style=\"background:#0b1018;color:#e2e8f0;font-family:'Microsoft YaHei UI',sans-serif;display:flex;align-items:center;justify-content:center;height:100vh;margin:0\"><div style=\"background:#141d2b;border:1px solid #334155;border-radius:12px;padding:28px 36px;text-align:center\"><h2 style=\"color:#22c55e;margin:0 0 8px\">百度网盘授权成功</h2><p style=\"color:#94a3b8;font-size:14px;margin:0\">您可以关闭此页面，返回 GameSaver 完成加密保存。</p></div></body></html>"
            } else {
                "<!doctype html><html lang=\"zh-CN\"><meta charset=\"utf-8\"><title>GameSaver 授权未完成</title><body style=\"background:#0b1018;color:#e2e8f0;font-family:'Microsoft YaHei UI',sans-serif;display:flex;align-items:center;justify-content:center;height:100vh;margin:0\"><div style=\"background:#141d2b;border:1px solid #f43f5e;border-radius:12px;padding:28px 36px;text-align:center\"><h2 style=\"color:#f43f5e;margin:0 0 8px\">百度网盘授权失败</h2><p style=\"color:#94a3b8;font-size:14px;margin:0\">请返回 GameSaver 查看错误详情并重试。</p></div></body></html>"
            };
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{html}",
                html.len()
            );
            let _ = sock.write_all(resp.as_bytes()).await;

            if let Some(c) = code_opt.filter(|s| !s.trim().is_empty()) {
                return Ok(c);
            }
            return Err(AppErrorPayload::validation(format!(
                "百度授权未返回授权码：{}",
                err_opt.unwrap_or_else(|| "用户取消或回调参数缺失".to_string())
            )));
        }
    })
    .await
    .map_err(|_| AppErrorPayload::new("OAUTH_TIMEOUT", "等待浏览器授权回调超时（180 秒）", true, None))??;

    Ok(exchange_baidu_oauth_code(DEFAULT_BAIDU_OAUTH_BASE, &ak, &sk, &code, &redirect).await?)
}

#[tauri::command]
pub async fn sync_baidu_oauth_exchange_code(
    app_key: String,
    secret_key: String,
    code: String,
    redirect_uri: Option<String>,
) -> Result<BaiduOAuthToken, AppErrorPayload> {
    let redirect = redirect_uri
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("oob");
    Ok(exchange_baidu_oauth_code(
        DEFAULT_BAIDU_OAUTH_BASE,
        &app_key,
        &secret_key,
        &code,
        redirect,
    )
    .await?)
}

fn parse_loopback_redirect(redirect_uri: &str) -> Result<(String, String), AppErrorPayload> {
    let rest = redirect_uri
        .strip_prefix("http://")
        .ok_or_else(|| {
            AppErrorPayload::validation(
                "一键浏览器回调地址必须以 http://127.0.0.1:<端口>/... 开头；若使用 oob 请使用手动换码",
            )
        })?;
    let (host_port, path_part) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    let (host, port) = host_port
        .split_once(':')
        .ok_or_else(|| AppErrorPayload::validation("回调地址缺少端口号（例如 http://127.0.0.1:49173/baidu/oauth/callback）"))?;
    if host != "127.0.0.1" && !host.eq_ignore_ascii_case("localhost") {
        return Err(AppErrorPayload::validation("本地回调地址仅允许 127.0.0.1 或 localhost"));
    }
    let _port_num: u16 = port
        .parse()
        .map_err(|_| AppErrorPayload::validation("回调地址端口号无效"))?;
    Ok((format!("127.0.0.1:{port}"), path_part.to_string()))
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
        } else if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16);
            let lo = (bytes[i + 2] as char).to_digit(16);
            if let (Some(h), Some(l)) = (hi, lo) {
                out.push(((h << 4) | l) as u8);
                i += 3;
                continue;
            }
            out.push(bytes[i]);
            i += 1;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

