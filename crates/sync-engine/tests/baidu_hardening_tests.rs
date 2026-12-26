use gamesaver_sync_engine::{
    BaiduAdapterConfig, BaiduNetdiskStorage, BaiduOAuthToken, RemoteStorage, SyncError,
};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

async fn read_http_req(
    sock: &mut tokio::net::TcpStream,
) -> Option<(String, HashMap<String, String>)> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let header_end;
    loop {
        let n = sock.read(&mut tmp).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            header_end = pos + 4;
            break;
        }
    }
    let head = String::from_utf8_lossy(&buf[..header_end]);
    let req_line = head.lines().next()?;
    let target = req_line.split_whitespace().nth(1)?.to_string();
    let mut content_len = 0usize;
    for line in head.lines().skip(1) {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("content-length") {
                content_len = v.trim().parse().unwrap_or(0);
            }
        }
    }
    while buf.len() < header_end + content_len {
        let n = sock.read(&mut tmp).await.ok()?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    let (path, qs) = target.split_once('?').unwrap_or((target.as_str(), ""));
    let mut q = HashMap::new();
    for pair in qs.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            q.insert(k.to_string(), v.replace("%2F", "/").replace("%2f", "/"));
        }
    }
    Some((path.to_string(), q))
}

#[tokio::test]
async fn baidu_pcs_error_code_token_refresh_persistence_and_pagination_over_1000() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let refresh_calls = Arc::new(AtomicUsize::new(0));
    let slice_calls = Arc::new(AtomicUsize::new(0));
    let refresh_calls_bg = refresh_calls.clone();
    let slice_calls_bg = slice_calls.clone();

    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let rc = refresh_calls_bg.clone();
            let sc = slice_calls_bg.clone();
            tokio::spawn(async move {
                let Some((path, q)) = read_http_req(&mut sock).await else {
                    return;
                };
                let (status, json) = if path == "/oauth/2.0/token" {
                    rc.fetch_add(1, Ordering::SeqCst);
                    (
                        "200 OK",
                        serde_json::json!({
                            "access_token": "fresh-tok-99",
                            "refresh_token": "fresh-ref-99",
                            "expires_in": 2592000
                        }),
                    )
                } else if path == "/rest/2.0/xpan/file" {
                    match q.get("method").map(String::as_str) {
                        Some("list") => {
                            let start: usize = q
                                .get("start")
                                .and_then(|s| s.parse().ok())
                                .unwrap_or(0);
                            let limit: usize = q
                                .get("limit")
                                .and_then(|s| s.parse().ok())
                                .unwrap_or(1000);
                            let total = 1250usize;
                            let end = (start + limit).min(total);
                            let list: Vec<_> = (start..end)
                                .map(|i| {
                                    serde_json::json!({
                                        "fs_id": (10_000 + i) as u64,
                                        "path": format!("/apps/GameSaver/v2/packs/p_{i:04}.gsp"),
                                        "size": 128,
                                        "isdir": 0,
                                        "server_mtime": 1700000000,
                                        "md5": "abc"
                                    })
                                })
                                .collect();
                            ("200 OK", serde_json::json!({ "errno": 0, "list": list }))
                        }
                        Some("precreate") => (
                            "200 OK",
                            serde_json::json!({ "errno": 0, "return_type": 1, "uploadid": "u-1" }),
                        ),
                        Some("create") => ("200 OK", serde_json::json!({ "errno": 0, "fs_id": 1 })),
                        Some("filemanager") => (
                            "200 OK",
                            serde_json::json!({
                                "errno": 12,
                                "info": [{ "errno": -9, "path": "/apps/GameSaver/v2/missing.bin" }]
                            }),
                        ),
                        _ => ("404 Not Found", serde_json::json!({ "errno": -7 })),
                    }
                } else if path == "/rest/2.0/pcs/superfile2" {
                    let hit = sc.fetch_add(1, Ordering::SeqCst);
                    if q.get("path").map(|p| p.contains("bad-pcs")).unwrap_or(false) {
                        // 模拟 PCS 服务端返回 error_code（无 errno 字段）
                        (
                            "400 Bad Request",
                            serde_json::json!({ "error_code": 31061, "error_msg": "file already exists or invalid" }),
                        )
                    } else if q.get("path").map(|p| p.contains("no-md5")).unwrap_or(false) {
                        ("200 OK", serde_json::json!({ "request_id": 123 }))
                    } else if hit == 0 && q.get("access_token").map(String::as_str) == Some("stale-tok") {
                        // PCS 令牌失效返回 error_code=111 -> 必须触发 OAuth 续期 + 持久化回调 + 重试成功
                        (
                            "401 Unauthorized",
                            serde_json::json!({ "error_code": 111, "error_msg": "Access token expired" }),
                        )
                    } else {
                        ("200 OK", serde_json::json!({ "md5": "slice-md5-ok" }))
                    }
                } else {
                    ("404 Not Found", serde_json::json!({ "errno": -7 }))
                };

                let body = serde_json::to_vec(&json).unwrap();
                let header = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = sock.write_all(header.as_bytes()).await;
                let _ = sock.write_all(&body).await;
            });
        }
    });

    let base = format!("http://{addr}");
    let persisted: Arc<Mutex<Vec<BaiduOAuthToken>>> = Arc::new(Mutex::new(Vec::new()));
    let persisted_cb = persisted.clone();

    let baidu = BaiduNetdiskStorage::new(BaiduAdapterConfig {
        access_token: "stale-tok".into(),
        remote_root: "/apps/GameSaver/v2".into(),
        app_key: Some("ak".into()),
        secret_key: Some("sk".into()),
        refresh_token: Some("ref-1".into()),
        oauth_api_base: format!("{base}/oauth/2.0"),
        pan_api_base: base.clone(),
        pcs_api_base: base,
        rate_limit_retry_ms: vec![10],
        ..BaiduAdapterConfig::default()
    })
    .unwrap()
    .with_token_refresh_callback(Arc::new(move |tok| {
        persisted_cb.lock().unwrap().push(tok);
    }));

    // 1. PCS error_code=111 自动触发 OAuth 续期并通过回调持久化新 token
    baidu
        .write("ok.bin", bytes::Bytes::from_static(b"hello"))
        .await
        .unwrap();
    assert_eq!(refresh_calls.load(Ordering::SeqCst), 1);
    {
        let saved_tokens = persisted.lock().unwrap();
        assert_eq!(saved_tokens.len(), 1);
        assert_eq!(saved_tokens[0].access_token, "fresh-tok-99");
        assert_eq!(saved_tokens[0].refresh_token.as_deref(), Some("fresh-ref-99"));
    }

    // 2. PCS 返回 error_code=31061（无 errno）必须报错，绝不静默成功
    let err_pcs = baidu
        .write("bad-pcs.bin", bytes::Bytes::from_static(b"bad"))
        .await
        .unwrap_err();
    assert!(matches!(err_pcs, SyncError::Storage(_)));

    // 3. superfile2 响应缺少 md5 校验字段必须报错
    let err_no_md5 = baidu
        .write("no-md5.bin", bytes::Bytes::from_static(b"nomd5"))
        .await
        .unwrap_err();
    assert!(matches!(err_no_md5, SyncError::Storage(_)));

    // 4. delete 遇到 errno=12 且 info 全为 -9（不存在）应幂等返回 Ok(())
    baidu.delete("missing.bin").await.unwrap();

    // 5. list 超过 1000 项时应自动按 start 分页拉全 1250 项，head 能命中第 2 页对象
    let all = baidu.list("packs").await.unwrap();
    assert_eq!(all.len(), 1250);
    let page2 = baidu.head("packs/p_1150.gsp").await.unwrap();
    assert!(page2.is_some());
}

#[tokio::test]
async fn baidu_list_populates_fs_id_cache_and_avoids_duplicate_list_on_read() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let list_calls = Arc::new(AtomicUsize::new(0));
    let metas_calls = Arc::new(AtomicUsize::new(0));
    let lc_bg = list_calls.clone();
    let mc_bg = metas_calls.clone();
    let base_bg = format!("http://{addr}");

    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let lc = lc_bg.clone();
            let mc = mc_bg.clone();
            let base = base_bg.clone();
            tokio::spawn(async move {
                let Some((path, q)) = read_http_req(&mut sock).await else {
                    return;
                };
                if path == "/download/file1" {
                    let body = b"cached-fs-id-payload";
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = sock.write_all(header.as_bytes()).await;
                    let _ = sock.write_all(body).await;
                    return;
                }
                let json = if path == "/rest/2.0/xpan/file" {
                    match q.get("method").map(String::as_str) {
                        Some("list") => {
                            lc.fetch_add(1, Ordering::SeqCst);
                            serde_json::json!({
                                "errno": 0,
                                "list": [{
                                    "fs_id": 778899u64,
                                    "path": "/apps/GameSaver/v2/refs/main__dev.ref",
                                    "size": 20,
                                    "isdir": 0,
                                    "server_mtime": 1700000000,
                                    "md5": "m1"
                                }]
                            })
                        }
                        Some("precreate") => {
                            serde_json::json!({ "errno": 0, "return_type": 2 })
                        }
                        _ => serde_json::json!({ "errno": 0 }),
                    }
                } else if path == "/rest/2.0/xpan/multimedia" {
                    mc.fetch_add(1, Ordering::SeqCst);
                    serde_json::json!({
                        "errno": 0,
                        "list": [{
                            "fs_id": 778899u64,
                            "size": 20,
                            "dlink": format!("{base}/download/file1")
                        }]
                    })
                } else {
                    serde_json::json!({ "errno": -7 })
                };
                let body = serde_json::to_vec(&json).unwrap();
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = sock.write_all(header.as_bytes()).await;
                let _ = sock.write_all(&body).await;
            });
        }
    });

    let base = format!("http://{addr}");
    let baidu = BaiduNetdiskStorage::new(BaiduAdapterConfig {
        access_token: "tok".into(),
        remote_root: "/apps/GameSaver/v2".into(),
        pan_api_base: base.clone(),
        pcs_api_base: base,
        ..BaiduAdapterConfig::default()
    })
    .unwrap();

    // 1. list 一次并预热 fs_id 缓存
    let entries = baidu.list("refs").await.unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(list_calls.load(Ordering::SeqCst), 1);

    // 2. 紧接着 head + read：必须直接命中缓存，list 计数仍为 1（零重复 list）
    assert!(baidu.head("refs/main__dev.ref").await.unwrap().is_some());
    let data = baidu.read("refs/main__dev.ref").await.unwrap();
    assert_eq!(data.as_ref(), b"cached-fs-id-payload");
    assert_eq!(list_calls.load(Ordering::SeqCst), 1);
    assert_eq!(metas_calls.load(Ordering::SeqCst), 1);

    // 3. write 后立即失效缓存 -> 再次 head 会重新向远端 list 查询
    baidu
        .write("refs/main__dev.ref", bytes::Bytes::from_static(b"updated"))
        .await
        .unwrap();
    let _ = baidu.head("refs/main__dev.ref").await.unwrap();
    assert_eq!(list_calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn baidu_retries_transient_pcs_idc_11015_and_503_errors_transparently() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let pcs_attempts = Arc::new(AtomicUsize::new(0));
    let pcs_bg = pcs_attempts.clone();

    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let attempts = pcs_bg.clone();
            tokio::spawn(async move {
                let Some((path, q)) = read_http_req(&mut sock).await else {
                    return;
                };
                let (status, json) = if path == "/rest/2.0/xpan/file" {
                    match q.get("method").map(String::as_str) {
                        Some("precreate") => (
                            "200 OK",
                            serde_json::json!({ "errno": 0, "return_type": 1, "uploadid": "u-idc" }),
                        ),
                        Some("create") => ("200 OK", serde_json::json!({ "errno": 0, "fs_id": 99 })),
                        _ => ("200 OK", serde_json::json!({ "errno": 0 })),
                    }
                } else if path == "/rest/2.0/pcs/superfile2" {
                    let n = attempts.fetch_add(1, Ordering::SeqCst);
                    if n == 0 {
                        (
                            "403 Forbidden",
                            serde_json::json!({ "error_code": -11015, "error_msg": "dest idc equal src idc" }),
                        )
                    } else if n == 1 {
                        ("503 Service Unavailable", serde_json::json!({ "error_code": 503 }))
                    } else {
                        ("200 OK", serde_json::json!({ "md5": "slice-ok" }))
                    }
                } else {
                    ("404 Not Found", serde_json::json!({ "errno": -7 }))
                };

                let body = serde_json::to_vec(&json).unwrap();
                let header = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = sock.write_all(header.as_bytes()).await;
                let _ = sock.write_all(&body).await;
            });
        }
    });

    let base = format!("http://{addr}");
    let baidu = BaiduNetdiskStorage::new(BaiduAdapterConfig {
        access_token: "tok".into(),
        remote_root: "/apps/GameSaver/v2".into(),
        pan_api_base: base.clone(),
        pcs_api_base: base,
        rate_limit_retry_ms: vec![10, 10, 10],
        ..BaiduAdapterConfig::default()
    })
    .unwrap();

    baidu
        .write("bodies/game/v1.zip", bytes::Bytes::from_static(b"payload"))
        .await
        .unwrap();
    assert_eq!(pcs_attempts.load(Ordering::SeqCst), 3);
}
