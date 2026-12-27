use crate::types::{BodyArchiveError, BodyProgressFn, BodyTransferProgress};
use gamesaver_sync_engine::CancelFlag;
use globset::{Glob, GlobSet, GlobSetBuilder};
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::Ordering;
use walkdir::WalkDir;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

const STREAM_BUF_BYTES: usize = 64 * 1024;
const HASH_BUF_BYTES: usize = 256 * 1024;

/// 已高度压缩的游戏媒体与打包资产扩展名：打包时走 `Stored` 零压缩直通，大游戏提速 5–10 倍
const PRECOMPRESSED_EXTS: &[&str] = &[
    "mp4", "m4v", "mkv", "webm", "avi", "mov", "usm", "bk2", "ogv", "ogg", "mp3", "m4a", "flac",
    "aac", "wem", "fsb", "png", "jpg", "jpeg", "webp", "gif", "zip", "7z", "rar", "gz", "zst",
    "xz", "bz2", "pak", "pck", "bundle", "ress", "resource", "unity3d", "rpa", "xp3", "cpk",
];

#[derive(Debug, Clone)]
pub struct PackageScanSummary {
    pub candidates: Vec<(PathBuf, String, u64)>,
    pub est_raw_bytes: u64,
}

fn is_cancelled(cancel: &Option<CancelFlag>) -> bool {
    cancel
        .as_ref()
        .map(|flag| flag.load(Ordering::Relaxed))
        .unwrap_or(false)
}

pub fn should_store_without_deflate(rel_path: &str) -> bool {
    let Some(ext) = Path::new(rel_path).extension().and_then(|s| s.to_str()) else {
        return false;
    };
    let lower = ext.to_ascii_lowercase();
    PRECOMPRESSED_EXTS.contains(&lower.as_str())
}

pub fn scan_package_candidates(
    install_root: &Path,
    excluded_patterns: &[String],
    cancel: &Option<CancelFlag>,
) -> Result<PackageScanSummary, BodyArchiveError> {
    let exclude_set = build_ci_globset(excluded_patterns);
    let mut candidates = Vec::new();
    let mut est_raw_bytes = 0u64;
    for entry in WalkDir::new(install_root)
        .follow_links(false)
        .into_iter()
        .flatten()
    {
        if is_cancelled(cancel) {
            return Err(BodyArchiveError::Cancelled);
        }
        if !entry.file_type().is_file() {
            continue;
        }
        let Ok(rel) = entry.path().strip_prefix(install_root) else {
            continue;
        };
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        if exclude_set
            .as_ref()
            .map(|g| g.is_match(rel_str.to_ascii_lowercase()))
            .unwrap_or(false)
        {
            continue;
        }
        let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
        est_raw_bytes = est_raw_bytes.saturating_add(size);
        candidates.push((entry.path().to_path_buf(), rel_str, size));
    }
    Ok(PackageScanSummary {
        candidates,
        est_raw_bytes,
    })
}

/// 磁盘流式 ZIP64 打包（支持 > 4 GiB 游戏本体与单文件，已压缩媒体资产零开销直通，每块响应取消）
pub fn package_candidates_to_zip_file(
    scan: PackageScanSummary,
    out_zip_path: &Path,
    cancel: Option<CancelFlag>,
    on_progress: Option<BodyProgressFn>,
) -> Result<(usize, u64, u64), BodyArchiveError> {
    if let Some(parent) = out_zip_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let part_path = PathBuf::from(format!("{}.part", out_zip_path.display()));
    let total_files = scan.candidates.len();
    let est_raw_bytes = scan.est_raw_bytes;

    let result: Result<(usize, u64), BodyArchiveError> = (|| {
        let out_file = File::create(&part_path)?;
        let mut writer = ZipWriter::new(BufWriter::with_capacity(256 * 1024, out_file));
        let fast_deflate_opts = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .compression_level(Some(1))
            .large_file(true)
            .unix_permissions(0o644);
        let stored_opts = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Stored)
            .large_file(true)
            .unix_permissions(0o644);
        let mut buf = vec![0u8; STREAM_BUF_BYTES];
        let mut file_count = 0usize;
        let mut total_raw_bytes = 0u64;
        let mut last_reported_bytes = 0u64;

        for (abs_path, rel_str, _) in scan.candidates {
            if is_cancelled(&cancel) {
                return Err(BodyArchiveError::Cancelled);
            }
            let opts = if should_store_without_deflate(&rel_str) {
                stored_opts
            } else {
                fast_deflate_opts
            };
            writer.start_file(&rel_str, opts)?;
            let mut src = BufReader::with_capacity(STREAM_BUF_BYTES, File::open(&abs_path)?);
            loop {
                if is_cancelled(&cancel) {
                    return Err(BodyArchiveError::Cancelled);
                }
                let n = src.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                writer.write_all(&buf[..n])?;
                total_raw_bytes = total_raw_bytes.saturating_add(n as u64);
                if let Some(cb) = &on_progress {
                    if total_raw_bytes.saturating_sub(last_reported_bytes) >= 4 * 1024 * 1024 {
                        last_reported_bytes = total_raw_bytes;
                        emit_pack_progress(cb, file_count, total_files, total_raw_bytes, est_raw_bytes);
                    }
                }
            }
            file_count += 1;
            if let Some(cb) = &on_progress {
                if file_count == total_files || file_count.is_multiple_of(12) {
                    last_reported_bytes = total_raw_bytes;
                    emit_pack_progress(cb, file_count, total_files, total_raw_bytes, est_raw_bytes);
                }
            }
        }
        let mut finished = writer.finish()?;
        finished.flush()?;
        Ok((file_count, total_raw_bytes))
    })();

    let (file_count, total_raw_bytes) = match result {
        Ok(v) => v,
        Err(e) => {
            let _ = fs::remove_file(&part_path);
            return Err(e);
        }
    };

    if out_zip_path.exists() {
        let _ = fs::remove_file(out_zip_path);
    }
    fs::rename(&part_path, out_zip_path)?;
    let archive_bytes = out_zip_path.metadata()?.len();
    Ok((file_count, total_raw_bytes, archive_bytes))
}

fn emit_pack_progress(
    cb: &BodyProgressFn,
    file_count: usize,
    total_files: usize,
    done_bytes: u64,
    est_raw_bytes: u64,
) {
    let ratio = if est_raw_bytes > 0 {
        (done_bytes as f64 / est_raw_bytes as f64).min(1.0)
    } else {
        1.0
    };
    let pct = 5 + (ratio * 35.0) as u8;
    cb(BodyTransferProgress {
        phase: "packaging".into(),
        stage: format!("正在流式打包纯净本体（已排除存档）：{file_count}/{total_files} 文件"),
        done_bytes,
        total_bytes: est_raw_bytes.max(done_bytes),
        done_files: file_count,
        total_files,
        percent: pct.min(40),
    });
}

/// 磁盘流式 BLAKE3 哈希计算（恒定 256 KiB 缓冲，响应取消）
pub fn hash_file_blake3(
    path: &Path,
    cancel: Option<CancelFlag>,
) -> Result<(String, u64), BodyArchiveError> {
    let mut file = File::open(path)?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; HASH_BUF_BYTES];
    let mut total = 0u64;
    loop {
        if is_cancelled(&cancel) {
            return Err(BodyArchiveError::Cancelled);
        }
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total = total.saturating_add(n as u64);
    }
    Ok((hasher.finalize().to_hex().to_string(), total))
}

/// 从大归档中流式切出单个分卷文件，同时计算该分卷的 BLAKE3（恒定 256 KiB 内存）
pub fn slice_file_to_volume(
    src: &Path,
    offset: u64,
    max_len: u64,
    dst: &Path,
    cancel: Option<CancelFlag>,
) -> Result<(u64, String), BodyArchiveError> {
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut input = File::open(src)?;
    input.seek(SeekFrom::Start(offset))?;
    let mut output = BufWriter::with_capacity(HASH_BUF_BYTES, File::create(dst)?);
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; HASH_BUF_BYTES];
    let mut remaining = max_len;
    let mut written = 0u64;

    while remaining > 0 {
        if is_cancelled(&cancel) {
            drop(output);
            let _ = fs::remove_file(dst);
            return Err(BodyArchiveError::Cancelled);
        }
        let to_read = (remaining as usize).min(buf.len());
        let n = input.read(&mut buf[..to_read])?;
        if n == 0 {
            break;
        }
        output.write_all(&buf[..n])?;
        hasher.update(&buf[..n]);
        written = written.saturating_add(n as u64);
        remaining = remaining.saturating_sub(n as u64);
    }
    output.flush()?;
    Ok((written, hasher.finalize().to_hex().to_string()))
}

/// 将已校验的多个分卷流式拼装回完整 ZIP64 归档，同时计算整包 BLAKE3
pub fn concat_volumes_to_file(
    parts: &[PathBuf],
    dst: &Path,
    cancel: Option<CancelFlag>,
) -> Result<(u64, String), BodyArchiveError> {
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = PathBuf::from(format!("{}.assembling", dst.display()));
    let mut output = BufWriter::with_capacity(HASH_BUF_BYTES, File::create(&tmp)?);
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; HASH_BUF_BYTES];
    let mut total = 0u64;

    for part in parts {
        let mut input = File::open(part)?;
        loop {
            if is_cancelled(&cancel) {
                drop(output);
                let _ = fs::remove_file(&tmp);
                return Err(BodyArchiveError::Cancelled);
            }
            let n = input.read(&mut buf)?;
            if n == 0 {
                break;
            }
            output.write_all(&buf[..n])?;
            hasher.update(&buf[..n]);
            total = total.saturating_add(n as u64);
        }
    }
    output.flush()?;
    drop(output);
    if dst.exists() {
        let _ = fs::remove_file(dst);
    }
    fs::rename(&tmp, dst)?;
    Ok((total, hasher.finalize().to_hex().to_string()))
}

/// 磁盘流式 ZIP/ZIP64 解压到指定临时目录（每个数据块检查取消令牌，严防路径遍历）
pub fn extract_zip_file_to_dir(
    zip_path: &Path,
    dest_dir: &Path,
    expected_files: usize,
    total_raw_bytes: u64,
    cancel: Option<CancelFlag>,
    on_progress: Option<BodyProgressFn>,
) -> Result<usize, BodyArchiveError> {
    fs::create_dir_all(dest_dir)?;
    let reader = BufReader::with_capacity(256 * 1024, File::open(zip_path)?);
    let mut archive = ZipArchive::new(reader)?;
    let mut extracted_files = 0usize;
    let mut written_bytes = 0u64;
    let mut last_reported_bytes = 0u64;
    let mut buf = vec![0u8; STREAM_BUF_BYTES];

    for i in 0..archive.len() {
        if is_cancelled(&cancel) {
            return Err(BodyArchiveError::Cancelled);
        }
        let mut entry = archive.by_index(i)?;
        let safe_rel = validate_safe_rel_path(entry.name())?;
        let out_path = dest_dir.join(safe_rel);
        if entry.is_dir() {
            fs::create_dir_all(&out_path)?;
        } else {
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut out_file = BufWriter::with_capacity(STREAM_BUF_BYTES, File::create(&out_path)?);
            loop {
                if is_cancelled(&cancel) {
                    return Err(BodyArchiveError::Cancelled);
                }
                let n = entry.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                out_file.write_all(&buf[..n])?;
                written_bytes = written_bytes.saturating_add(n as u64);
                if let Some(cb) = &on_progress {
                    if written_bytes.saturating_sub(last_reported_bytes) >= 4 * 1024 * 1024 {
                        last_reported_bytes = written_bytes;
                        emit_extract_progress(
                            cb,
                            extracted_files,
                            expected_files,
                            written_bytes,
                            total_raw_bytes,
                        );
                    }
                }
            }
            out_file.flush()?;
            extracted_files += 1;
            if let Some(cb) = &on_progress {
                if extracted_files == expected_files || extracted_files.is_multiple_of(12) {
                    last_reported_bytes = written_bytes;
                    emit_extract_progress(
                        cb,
                        extracted_files,
                        expected_files,
                        written_bytes,
                        total_raw_bytes,
                    );
                }
            }
        }
    }
    Ok(extracted_files)
}

fn emit_extract_progress(
    cb: &BodyProgressFn,
    extracted_files: usize,
    expected_files: usize,
    written_bytes: u64,
    total_raw_bytes: u64,
) {
    let ratio = if total_raw_bytes > 0 {
        (written_bytes as f64 / total_raw_bytes as f64).min(1.0)
    } else if expected_files > 0 {
        (extracted_files as f64 / expected_files as f64).min(1.0)
    } else {
        1.0
    };
    let pct = 70 + (ratio * 22.0) as u8;
    cb(BodyTransferProgress {
        phase: "extracting".into(),
        stage: format!(
            "正在流式解压本体文件：{extracted_files}/{}",
            expected_files.max(extracted_files)
        ),
        done_bytes: written_bytes,
        total_bytes: total_raw_bytes.max(written_bytes),
        done_files: extracted_files,
        total_files: expected_files.max(extracted_files),
        percent: pct.min(92),
    });
}

pub fn validate_safe_rel_path(raw: &str) -> Result<PathBuf, BodyArchiveError> {
    let p = Path::new(raw);
    let mut clean = PathBuf::new();
    for c in p.components() {
        match c {
            Component::Normal(part) => clean.push(part),
            Component::CurDir => {}
            _ => return Err(BodyArchiveError::UnsafeArchiveEntry(raw.to_string())),
        }
    }
    if clean.as_os_str().is_empty() {
        return Err(BodyArchiveError::UnsafeArchiveEntry(raw.to_string()));
    }
    Ok(clean)
}

pub fn build_ci_globset(patterns: &[String]) -> Option<GlobSet> {
    if patterns.is_empty() {
        return None;
    }
    let mut builder = GlobSetBuilder::new();
    for p in patterns {
        if let Ok(g) = Glob::new(&p.to_ascii_lowercase()) {
            builder.add(g);
        }
    }
    builder.build().ok()
}
