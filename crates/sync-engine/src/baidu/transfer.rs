use super::{BaiduNetdiskStorage, BAIDU_SLICE_BYTES};
use crate::error::SyncError;
use crate::storage::{CancelFlag, FileTransferOptions, MultipartResumeState, TransferProgressFn};
use bytes::Bytes;
use md5::{Digest, Md5};
use std::fs::{self, File};
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::atomic::Ordering;

impl BaiduNetdiskStorage {
    async fn fetch_dlink_by_fs_id(&self, fs_id: u64) -> Result<Option<(String, u64)>, SyncError> {
        let metas_url = format!(
            "{}/rest/2.0/xpan/multimedia",
            self.cfg.pan_api_base.trim_end_matches('/')
        );
        let fsids_param = format!("[{fs_id}]");
        let meta = match self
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
            .await
        {
            Ok(v) => v,
            Err(SyncError::NotFound(_)) => return Ok(None),
            Err(e) => return Err(e),
        };

        let Some(item) = meta
            .get("list")
            .and_then(|v| v.as_array())
            .and_then(|arr| arr.first())
        else {
            return Ok(None);
        };
        let Some(dlink) = item.get("dlink").and_then(|v| v.as_str()) else {
            return Ok(None);
        };
        let expected_size = item.get("size").and_then(|v| v.as_u64()).unwrap_or(0);
        Ok(Some((dlink.to_string(), expected_size)))
    }

    async fn resolve_dlink(&self, path: &str) -> Result<(String, u64), SyncError> {
        let full = self.full_remote_path(path);
        if let Some((cached_id, _)) = self.fs_cache.get(&full).await {
            if let Some(hit) = self.fetch_dlink_by_fs_id(cached_id).await? {
                return Ok(hit);
            }
            // 缓存的 fs_id 可能因远端覆写/删除失效，清除后回退一次实时目录查询
            self.fs_cache.invalidate(&full).await;
        }
        let (fs_id, _) = self
            .resolve_fs_id_uncached(path)
            .await?
            .ok_or_else(|| SyncError::NotFound(path.to_string()))?;
        self.fetch_dlink_by_fs_id(fs_id)
            .await?
            .ok_or_else(|| SyncError::Storage("filemetas 未返回有效 dlink".into()))
    }

    pub(super) async fn read_internal(
        &self,
        path: &str,
        on_progress: Option<TransferProgressFn>,
    ) -> Result<Bytes, SyncError> {
        let (dlink, expected_size) = self.resolve_dlink(path).await?;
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

    /// 流式下载远端大文件到本地磁盘（恒定小内存占用，每块检查取消令牌）
    pub(super) async fn read_to_file_internal(
        &self,
        path: &str,
        local_path: &Path,
        opts: FileTransferOptions,
    ) -> Result<u64, SyncError> {
        if opts.is_cancelled() {
            return Err(SyncError::Cancelled);
        }
        let (dlink, expected_size) = self.resolve_dlink(path).await?;
        if opts.is_cancelled() {
            return Err(SyncError::Cancelled);
        }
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

        if let Some(parent) = local_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let file = File::create(local_path)?;
        let mut writer = BufWriter::with_capacity(256 * 1024, file);
        let total_bytes = resp.content_length().unwrap_or(expected_size);
        let mut written: u64 = 0;
        if let Some(cb) = &opts.on_progress {
            cb(0, total_bytes);
        }

        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| SyncError::Storage(format!("读取下载流失败：{e}")))?
        {
            if opts.is_cancelled() {
                drop(writer);
                return Err(SyncError::Cancelled);
            }
            writer.write_all(&chunk)?;
            written = written.saturating_add(chunk.len() as u64);
            if let Some(cb) = &opts.on_progress {
                cb(written, total_bytes.max(written));
            }
        }
        writer.flush()?;
        Ok(written)
    }

    pub(super) async fn write_internal(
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

        let (upload_id, return_type) = self
            .precreate_remote(&full, total_bytes, &block_list_json)
            .await?;
        if return_type == 2 {
            self.fs_cache.invalidate(&full).await;
            if let Some(cb) = &on_progress {
                cb(total_bytes, total_bytes);
            }
            return Ok(());
        }

        let mut uploaded_bytes: u64 = 0;
        for (partseq, slice) in slices.iter().enumerate() {
            self.upload_slice_bytes(&full, &upload_id, partseq, slice.to_vec())
                .await?;
            uploaded_bytes = uploaded_bytes.saturating_add(slice.len() as u64);
            if let Some(cb) = &on_progress {
                cb(uploaded_bytes.min(total_bytes), total_bytes);
            }
        }

        self.create_remote(&full, total_bytes, &upload_id, &block_list_json)
            .await?;
        self.fs_cache.invalidate(&full).await;
        if let Some(cb) = &on_progress {
            cb(total_bytes, total_bytes);
        }
        Ok(())
    }

    /// 磁盘流式 4 MiB 分片上传（支持断点续传已传分片与实时取消，恒定 4 MiB 内存）
    pub(super) async fn write_file_internal(
        &self,
        path: &str,
        local_path: &Path,
        opts: FileTransferOptions,
    ) -> Result<(), SyncError> {
        if opts.is_cancelled() {
            return Err(SyncError::Cancelled);
        }
        let full = self.full_remote_path(path);
        let (total_bytes, block_md5s) =
            compute_file_slice_md5s(local_path, opts.cancel.clone()).await?;
        let total_parts = block_md5s.len();
        let block_list_json =
            serde_json::to_string(&block_md5s).map_err(|e| SyncError::Codec(e.to_string()))?;

        // 若存在有效分片续传检查点，先尝试直接续传未完成分片；若 upload_id 过期则自动降级重开
        if let Some(resume) = opts
            .resume
            .as_ref()
            .filter(|r| !r.upload_id.is_empty() && r.total_parts == total_parts)
        {
            match self
                .upload_file_parts_and_commit(
                    &full,
                    local_path,
                    total_bytes,
                    total_parts,
                    &block_list_json,
                    resume.clone(),
                    &opts,
                )
                .await
            {
                Ok(()) => return Ok(()),
                Err(SyncError::Cancelled) => return Err(SyncError::Cancelled),
                Err(_) => {
                    // 远端 uploadid 过期或失效，自动清理旧断点并重新 precreate
                }
            }
        }

        if opts.is_cancelled() {
            return Err(SyncError::Cancelled);
        }
        if let Some(cb) = &opts.on_progress {
            cb(0, total_bytes);
        }
        let (upload_id, return_type) = self
            .precreate_remote(&full, total_bytes, &block_list_json)
            .await?;
        if return_type == 2 {
            if let Some(cb) = &opts.on_progress {
                cb(total_bytes, total_bytes);
            }
            return Ok(());
        }

        let fresh_state = MultipartResumeState {
            upload_id,
            uploaded_parts: Vec::new(),
            total_parts,
        };
        if let Some(cp) = &opts.on_checkpoint {
            cp(&fresh_state);
        }
        self.upload_file_parts_and_commit(
            &full,
            local_path,
            total_bytes,
            total_parts,
            &block_list_json,
            fresh_state,
            &opts,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn upload_file_parts_and_commit(
        &self,
        full: &str,
        local_path: &Path,
        total_bytes: u64,
        total_parts: usize,
        block_list_json: &str,
        mut state: MultipartResumeState,
        opts: &FileTransferOptions,
    ) -> Result<(), SyncError> {
        let mut uploaded_bytes: u64 = state
            .uploaded_parts
            .iter()
            .map(|&idx| slice_len_for_part(idx, total_bytes))
            .sum();
        if let Some(cb) = &opts.on_progress {
            cb(uploaded_bytes.min(total_bytes), total_bytes);
        }

        for partseq in 0..total_parts {
            if state.uploaded_parts.contains(&partseq) {
                continue;
            }
            if opts.is_cancelled() {
                return Err(SyncError::Cancelled);
            }
            let payload = read_file_slice(local_path, partseq).await?;
            let slice_len = payload.len() as u64;
            self.upload_slice_bytes(full, &state.upload_id, partseq, payload)
                .await?;
            uploaded_bytes = uploaded_bytes.saturating_add(slice_len);
            state.uploaded_parts.push(partseq);
            state.uploaded_parts.sort_unstable();
            state.uploaded_parts.dedup();
            if let Some(cp) = &opts.on_checkpoint {
                cp(&state);
            }
            if let Some(cb) = &opts.on_progress {
                cb(uploaded_bytes.min(total_bytes), total_bytes);
            }
        }

        if opts.is_cancelled() {
            return Err(SyncError::Cancelled);
        }
        self.create_remote(full, total_bytes, &state.upload_id, block_list_json)
            .await?;
        self.fs_cache.invalidate(full).await;
        if let Some(cb) = &opts.on_progress {
            cb(total_bytes, total_bytes);
        }
        Ok(())
    }

    async fn precreate_remote(
        &self,
        full: &str,
        total_bytes: u64,
        block_list_json: &str,
    ) -> Result<(String, i64), SyncError> {
        let pre_url = format!(
            "{}/rest/2.0/xpan/file",
            self.cfg.pan_api_base.trim_end_matches('/')
        );
        let size_str = total_bytes.to_string();
        let pre = self
            .send_json_with_retry(|token| {
                self.client
                    .post(&pre_url)
                    .query(&[
                        ("method", "precreate"),
                        ("access_token", token.as_str()),
                    ])
                    .form(&[
                        ("path", full),
                        ("size", size_str.as_str()),
                        ("isdir", "0"),
                        ("autoinit", "1"),
                        ("rtype", "3"),
                        ("block_list", block_list_json),
                    ])
                    .send()
            })
            .await?;
        let upload_id = pre
            .get("uploadid")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let return_type = pre.get("return_type").and_then(|v| v.as_i64()).unwrap_or(1);
        Ok((upload_id, return_type))
    }

    async fn upload_slice_bytes(
        &self,
        full: &str,
        upload_id: &str,
        partseq: usize,
        payload: Vec<u8>,
    ) -> Result<(), SyncError> {
        let pcs_url = format!(
            "{}/rest/2.0/pcs/superfile2",
            self.cfg.pcs_api_base.trim_end_matches('/')
        );
        let seq_str = partseq.to_string();
        let val = self
            .send_json_with_retry(|token| {
                let part = reqwest::multipart::Part::bytes(payload.clone()).file_name("chunk");
                let form = reqwest::multipart::Form::new().part("file", part);
                self.client
                    .post(&pcs_url)
                    .query(&[
                        ("method", "upload"),
                        ("access_token", token.as_str()),
                        ("type", "tmpfile"),
                        ("path", full),
                        ("uploadid", upload_id),
                        ("partseq", seq_str.as_str()),
                    ])
                    .multipart(form)
                    .send()
            })
            .await?;
        let md5_ok = val
            .get("md5")
            .and_then(|v| v.as_str())
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false);
        if !md5_ok {
            return Err(SyncError::Storage(format!(
                "百度分片上传未返回有效 md5 校验字段 (partseq={partseq}): {val}"
            )));
        }
        Ok(())
    }

    async fn create_remote(
        &self,
        full: &str,
        total_bytes: u64,
        upload_id: &str,
        block_list_json: &str,
    ) -> Result<(), SyncError> {
        let pre_url = format!(
            "{}/rest/2.0/xpan/file",
            self.cfg.pan_api_base.trim_end_matches('/')
        );
        let size_str = total_bytes.to_string();
        self.send_json_with_retry(|token| {
            self.client
                .post(&pre_url)
                .query(&[
                    ("method", "create"),
                    ("access_token", token.as_str()),
                ])
                .form(&[
                    ("path", full),
                    ("size", size_str.as_str()),
                    ("isdir", "0"),
                    ("rtype", "3"),
                    ("uploadid", upload_id),
                    ("block_list", block_list_json),
                ])
                .send()
        })
        .await?;
        Ok(())
    }
}

async fn compute_file_slice_md5s(
    local_path: &Path,
    cancel: Option<CancelFlag>,
) -> Result<(u64, Vec<String>), SyncError> {
    let owned = local_path.to_path_buf();
    tokio::task::spawn_blocking(move || -> Result<(u64, Vec<String>), SyncError> {
        let mut file = File::open(&owned)?;
        let total_bytes = file.metadata()?.len();
        if total_bytes == 0 {
            return Ok((0, vec![md5_hex(&[])]));
        }
        let mut buf = vec![0u8; BAIDU_SLICE_BYTES];
        let mut md5s = Vec::new();
        loop {
            if cancel
                .as_ref()
                .map(|c| c.load(Ordering::Relaxed))
                .unwrap_or(false)
            {
                return Err(SyncError::Cancelled);
            }
            let n = read_up_to(&mut file, &mut buf)?;
            if n == 0 {
                break;
            }
            md5s.push(md5_hex(&buf[..n]));
        }
        Ok((total_bytes, md5s))
    })
    .await
    .map_err(|e| SyncError::Storage(format!("计算分片 MD5 失败：{e}")))?
}

async fn read_file_slice(local_path: &Path, partseq: usize) -> Result<Vec<u8>, SyncError> {
    let owned = local_path.to_path_buf();
    tokio::task::spawn_blocking(move || -> Result<Vec<u8>, SyncError> {
        let mut file = File::open(&owned)?;
        let offset = (partseq as u64).saturating_mul(BAIDU_SLICE_BYTES as u64);
        file.seek(SeekFrom::Start(offset))?;
        let mut buf = vec![0u8; BAIDU_SLICE_BYTES];
        let n = read_up_to(&mut file, &mut buf)?;
        buf.truncate(n);
        Ok(buf)
    })
    .await
    .map_err(|e| SyncError::Storage(format!("读取本地分片失败：{e}")))?
}

fn read_up_to(file: &mut File, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut filled = 0usize;
    while filled < buf.len() {
        let n = file.read(&mut buf[filled..])?;
        if n == 0 {
            break;
        }
        filled += n;
    }
    Ok(filled)
}

fn slice_len_for_part(partseq: usize, total_bytes: u64) -> u64 {
    let start = (partseq as u64).saturating_mul(BAIDU_SLICE_BYTES as u64);
    if start >= total_bytes {
        return 0;
    }
    (total_bytes - start).min(BAIDU_SLICE_BYTES as u64)
}

fn md5_hex(bytes: &[u8]) -> String {
    let mut hasher = Md5::new();
    hasher.update(bytes);
    crate::crypto::hex_encode(&hasher.finalize())
}
