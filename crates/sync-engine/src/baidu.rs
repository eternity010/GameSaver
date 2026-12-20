use crate::error::SyncError;
use crate::storage::{normalize_rel_path, RemoteCapabilities, RemoteEntry, RemoteStorage, DEFAULT_TARGET_PACK_BYTES};
use async_trait::async_trait;
use bytes::Bytes;
use md5::{Digest, Md5};
use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize};
use std::time::Duration;

const BAIDU_SLICE_BYTES: usize = 4 * 1024 * 1024;
const BAIDU_ERR_NOT_FOUND: i64 = -9;
const BAIDU_ERR_FILE_NOT_EXIST: i64 = -7;
const BAIDU_ERR_TOKEN_EXPIRED: i64 = -6;
const BAIDU_ERR_RATE_LIMIT: i64 = 31034;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BaiduAdapterConfig {
    pub access_token: String,
    /// 网盘根目录（如 `/apps/GameSaver/v2`）
    pub remote_root: String,
    #[serde(default = "default_pan_base")]
    pub pan_api_base: String,
    #[serde(default = "default_pcs_base")]
    pub pcs_api_base: String,
    #[serde(default = "default_retry_delays")]
    pub rate_limit_retry_ms: Vec<u64>,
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

/// 百度网盘专用适配器：实现与 OpenDAL 完全相同的 `RemoteStorage` Trait。
/// - 4 MiB 分片 MD5 预创建 + superfile2 上传 + create 合并；
/// - 针对 HTTP 429 与 errno 31034 做指数退避重试；
/// - `supports_range_read = false`（上层自动走 Packfile 整包拉取缓存，极大幅降低请求数）。
pub struct BaiduNetdiskStorage {
    client: Client,
    cfg: BaiduAdapterConfig,
}

impl BaiduNetdiskStorage {
    pub fn new(cfg: BaiduAdapterConfig) -> Result<Self, SyncError> {
        let client = Client::builder()
            .user_agent("pan.baidu.com")
            .timeout(Duration::from_secs(60))
            .build()
            .map_err(|e| SyncError::Storage(format!("初始化 HTTP 客户端失败：{e}")))?;
        Ok(Self { client, cfg })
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
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = Result<reqwest::Response, reqwest::Error>>,
    {
        let max_retries = self.cfg.rate_limit_retry_ms.len();
        let mut attempt = 0usize;
        loop {
            let resp = make_req()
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
            .send_json_with_retry(|| {
                self.client
                    .get(&url)
                    .query(&[
                        ("method", "list"),
                        ("access_token", self.cfg.access_token.as_str()),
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
            .send_json_with_retry(|| {
                self.client
                    .get(&url)
                    .query(&[
                        ("method", "list"),
                        ("access_token", self.cfg.access_token.as_str()),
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
            .send_json_with_retry(|| {
                self.client
                    .get(&metas_url)
                    .query(&[
                        ("method", "filemetas"),
                        ("access_token", self.cfg.access_token.as_str()),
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

        let sep = if dlink.contains('?') { '&' } else { '?' };
        let dl_url = format!("{dlink}{sep}access_token={}", self.cfg.access_token);
        let resp = self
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
        resp.bytes()
            .await
            .map_err(|e| SyncError::Storage(format!("读取下载流失败：{e}")))
    }

    async fn read_range(&self, _path: &str, _offset: u64, _len: u64) -> Result<Bytes, SyncError> {
        Err(SyncError::UnsupportedOperation(
            "百度网盘适配器采用整包 Packfile 缓存读取，不走碎片 Range 请求".to_string(),
        ))
    }

    async fn write(&self, path: &str, data: Bytes) -> Result<(), SyncError> {
        let full = self.full_remote_path(path);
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
            .send_json_with_retry(|| {
                self.client
                    .post(&pre_url)
                    .query(&[
                        ("method", "precreate"),
                        ("access_token", self.cfg.access_token.as_str()),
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
        if return_type != 2 {
            let pcs_url = format!(
                "{}/rest/2.0/pcs/superfile2",
                self.cfg.pcs_api_base.trim_end_matches('/')
            );
            for (partseq, slice) in slices.iter().enumerate() {
                let seq_str = partseq.to_string();
                let payload = slice.to_vec();
                self.send_json_with_retry(|| {
                    let part = reqwest::multipart::Part::bytes(payload.clone()).file_name("chunk");
                    let form = reqwest::multipart::Form::new().part("file", part);
                    self.client
                        .post(&pcs_url)
                        .query(&[
                            ("method", "upload"),
                            ("access_token", self.cfg.access_token.as_str()),
                            ("type", "tmpfile"),
                            ("path", full.as_str()),
                            ("uploadid", uploadid.as_str()),
                            ("partseq", seq_str.as_str()),
                        ])
                        .multipart(form)
                        .send()
                })
                .await?;
            }

            // 3. create 合并生效
            self.send_json_with_retry(|| {
                self.client
                    .post(&pre_url)
                    .query(&[
                        ("method", "create"),
                        ("access_token", self.cfg.access_token.as_str()),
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
        }

        Ok(())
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
            .send_json_with_retry(|| {
                self.client
                    .post(&url)
                    .query(&[
                        ("method", "filemanager"),
                        ("access_token", self.cfg.access_token.as_str()),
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
