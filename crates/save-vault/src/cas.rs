use crate::error::VaultError;
use crate::manifest::ObjectStorageRef;
use fastcdc::v2020::FastCDC;
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

/// <= 4 MiB 走整文件 BLAKE3 去重；> 4 MiB 自动切入 FastCDC 内容定义分块去重
pub const INLINE_WHOLE_FILE_MAX: u64 = 4 * 1024 * 1024;
pub const FASTCDC_MIN_BYTES: u32 = 256 * 1024;
pub const FASTCDC_AVG_BYTES: u32 = 1024 * 1024;
pub const FASTCDC_MAX_BYTES: u32 = 4 * 1024 * 1024;
const ZSTD_LEVEL: i32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CasObjectKind {
    WholeFile,
    Chunk,
    ChunkList,
    RegistryTree,
}

impl CasObjectKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::WholeFile => "whole_file",
            Self::Chunk => "chunk",
            Self::ChunkList => "chunk_list",
            Self::RegistryTree => "registry_tree",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChunkList {
    pub format_version: u32,
    pub total_raw_bytes: u64,
    pub full_content_hash: String,
    pub chunks: Vec<ChunkDescriptor>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChunkDescriptor {
    pub hash: String,
    pub raw_bytes: u32,
}

#[derive(Debug, Clone)]
pub struct StoredObjectMeta {
    pub object_hash: String,
    pub kind: CasObjectKind,
    pub raw_bytes: u64,
    pub stored_bytes: u64,
    pub newly_written: bool,
}

#[derive(Debug, Clone)]
pub struct StoredFileResult {
    pub content_hash: String,
    pub raw_bytes: u64,
    pub storage: ObjectStorageRef,
    pub touched_objects: Vec<StoredObjectMeta>,
}

#[derive(Debug, Clone)]
pub struct CasStore {
    objects_root: PathBuf,
}

impl CasStore {
    pub fn new(objects_root: PathBuf) -> Result<Self, VaultError> {
        fs::create_dir_all(&objects_root)?;
        Ok(Self { objects_root })
    }

    pub fn objects_root(&self) -> &Path {
        &self.objects_root
    }

    pub fn object_path(&self, hash: &str) -> Result<PathBuf, VaultError> {
        if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(VaultError::CorruptedCasObject {
                hash: hash.to_string(),
                reason: "非法 BLAKE3 十六进制哈希".to_string(),
            });
        }
        Ok(self
            .objects_root
            .join(&hash[..2])
            .join(format!("{hash}.zst")))
    }

    pub fn exists(&self, hash: &str) -> bool {
        self.object_path(hash).map(|p| p.is_file()).unwrap_or(false)
    }

    /// 原子写入单个内容寻址对象（若已存在则去重跳过，不重复写盘）
    pub fn put_bytes(&self, kind: CasObjectKind, raw: &[u8]) -> Result<StoredObjectMeta, VaultError> {
        let hash = blake3::hash(raw).to_hex().to_string();
        let target = self.object_path(&hash)?;
        if target.is_file() {
            let stored_bytes = fs::metadata(&target)?.len();
            return Ok(StoredObjectMeta {
                object_hash: hash,
                kind,
                raw_bytes: raw.len() as u64,
                stored_bytes,
                newly_written: false,
            });
        }

        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        let compressed = zstd::encode_all(raw, ZSTD_LEVEL)
            .map_err(|e| VaultError::Codec(format!("zstd compress failed: {e}")))?;
        let stored_bytes = compressed.len() as u64;

        let tmp = target.with_extension(format!("zst.tmp.{}", uuid::Uuid::new_v4()));
        {
            let mut f = File::create(&tmp)?;
            f.write_all(&compressed)?;
            f.sync_all()?;
        }
        // 若并发写入刚巧创建了同一内容寻址文件，安全丢弃 tmp
        if target.is_file() {
            let _ = fs::remove_file(&tmp);
            let existing_len = fs::metadata(&target)?.len();
            return Ok(StoredObjectMeta {
                object_hash: hash,
                kind,
                raw_bytes: raw.len() as u64,
                stored_bytes: existing_len,
                newly_written: false,
            });
        }
        fs::rename(&tmp, &target)?;

        Ok(StoredObjectMeta {
            object_hash: hash,
            kind,
            raw_bytes: raw.len() as u64,
            stored_bytes,
            newly_written: true,
        })
    }

    /// 混合写入文件：<= 4 MiB 整文件存储，> 4 MiB 自动切入 FastCDC 内容定义分块去重
    pub fn put_file(&self, file_path: &Path) -> Result<StoredFileResult, VaultError> {
        let raw = fs::read(file_path)?;
        self.put_file_bytes(&raw)
    }

    pub fn put_file_bytes(&self, raw: &[u8]) -> Result<StoredFileResult, VaultError> {
        let raw_len = raw.len() as u64;
        let full_hash = blake3::hash(raw).to_hex().to_string();

        if raw_len <= INLINE_WHOLE_FILE_MAX {
            let meta = self.put_bytes(CasObjectKind::WholeFile, raw)?;
            return Ok(StoredFileResult {
                content_hash: full_hash,
                raw_bytes: raw_len,
                storage: ObjectStorageRef::WholeFile {
                    object_hash: meta.object_hash.clone(),
                },
                touched_objects: vec![meta],
            });
        }

        // > 4 MiB: FastCDC 分块去重
        let chunker = FastCDC::new(raw, FASTCDC_MIN_BYTES, FASTCDC_AVG_BYTES, FASTCDC_MAX_BYTES);
        let mut touched_objects = Vec::new();
        let mut descriptors = Vec::new();
        for chunk in chunker {
            let slice = &raw[chunk.offset..chunk.offset + chunk.length];
            let meta = self.put_bytes(CasObjectKind::Chunk, slice)?;
            descriptors.push(ChunkDescriptor {
                hash: meta.object_hash.clone(),
                raw_bytes: chunk.length as u32,
            });
            touched_objects.push(meta);
        }

        let chunk_list = ChunkList {
            format_version: 1,
            total_raw_bytes: raw_len,
            full_content_hash: full_hash.clone(),
            chunks: descriptors,
        };
        let chunk_count = chunk_list.chunks.len() as u32;
        let encoded_list = postcard::to_stdvec(&chunk_list)
            .map_err(|e| VaultError::Codec(format!("encode ChunkList: {e}")))?;
        let list_meta = self.put_bytes(CasObjectKind::ChunkList, &encoded_list)?;
        let list_hash = list_meta.object_hash.clone();
        touched_objects.push(list_meta);

        Ok(StoredFileResult {
            content_hash: full_hash,
            raw_bytes: raw_len,
            storage: ObjectStorageRef::Chunked {
                chunk_list_hash: list_hash,
                chunk_count,
            },
            touched_objects,
        })
    }

    /// 读取并强制校验 BLAKE3 完整性
    pub fn read_verified_bytes(&self, expected_hash: &str) -> Result<Vec<u8>, VaultError> {
        let path = self.object_path(expected_hash)?;
        if !path.is_file() {
            return Err(VaultError::MissingCasObject(expected_hash.to_string()));
        }
        let compressed = fs::read(&path)?;
        let raw = zstd::decode_all(compressed.as_slice()).map_err(|e| {
            VaultError::CorruptedCasObject {
                hash: expected_hash.to_string(),
                reason: format!("zstd 解压失败：{e}"),
            }
        })?;
        let actual = blake3::hash(&raw).to_hex().to_string();
        if actual != expected_hash {
            return Err(VaultError::CorruptedCasObject {
                hash: expected_hash.to_string(),
                reason: format!("BLAKE3 不匹配（实际 {actual}）"),
            });
        }
        Ok(raw)
    }

    /// 读取本地 CAS 已压缩好的原始 `.zst` 字节（供 Packfile 打包零重复压缩直接搬运）
    pub fn read_raw_compressed(&self, hash: &str) -> Result<Vec<u8>, VaultError> {
        let path = self.object_path(hash)?;
        if !path.is_file() {
            return Err(VaultError::MissingCasObject(hash.to_string()));
        }
        Ok(fs::read(&path)?)
    }

    /// 导入远端 Packfile 中的已压缩 `.zst` 字节，强制解压校验 BLAKE3 无损后原子写入本地 CAS
    pub fn put_raw_compressed_verified(
        &self,
        kind: CasObjectKind,
        expected_hash: &str,
        compressed: &[u8],
    ) -> Result<StoredObjectMeta, VaultError> {
        let raw = zstd::decode_all(compressed).map_err(|e| VaultError::CorruptedCasObject {
            hash: expected_hash.to_string(),
            reason: format!("远端对象 zstd 解压失败：{e}"),
        })?;
        let actual = blake3::hash(&raw).to_hex().to_string();
        if actual != expected_hash {
            return Err(VaultError::CorruptedCasObject {
                hash: expected_hash.to_string(),
                reason: format!("远端对象 BLAKE3 不匹配（实际 {actual}）"),
            });
        }
        let target = self.object_path(expected_hash)?;
        if target.is_file() {
            let stored_bytes = fs::metadata(&target)?.len();
            return Ok(StoredObjectMeta {
                object_hash: expected_hash.to_string(),
                kind,
                raw_bytes: raw.len() as u64,
                stored_bytes,
                newly_written: false,
            });
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp = target.with_extension(format!("zst.tmp.{}", uuid::Uuid::new_v4()));
        {
            let mut f = File::create(&tmp)?;
            f.write_all(compressed)?;
            f.sync_all()?;
        }
        if target.is_file() {
            let _ = fs::remove_file(&tmp);
        } else {
            fs::rename(&tmp, &target)?;
        }
        Ok(StoredObjectMeta {
            object_hash: expected_hash.to_string(),
            kind,
            raw_bytes: raw.len() as u64,
            stored_bytes: compressed.len() as u64,
            newly_written: true,
        })
    }

    /// 将整文件或 FastCDC 分块文件完整重建到目标路径，并执行整文件 BLAKE3 强校验
    pub fn extract_file_verified(
        &self,
        storage: &ObjectStorageRef,
        expected_content_hash: &str,
        dest_path: &Path,
    ) -> Result<(), VaultError> {
        if let Some(parent) = dest_path.parent() {
            fs::create_dir_all(parent)?;
        }
        match storage {
            ObjectStorageRef::WholeFile { object_hash } => {
                let raw = self.read_verified_bytes(object_hash)?;
                let actual = blake3::hash(&raw).to_hex().to_string();
                if actual != expected_content_hash {
                    return Err(VaultError::CorruptedCasObject {
                        hash: expected_content_hash.to_string(),
                        reason: format!("文件内容哈希不匹配（实际 {actual}）"),
                    });
                }
                fs::write(dest_path, &raw)?;
            }
            ObjectStorageRef::Chunked {
                chunk_list_hash, ..
            } => {
                let list_raw = self.read_verified_bytes(chunk_list_hash)?;
                let chunk_list: ChunkList = postcard::from_bytes(&list_raw).map_err(|e| {
                    VaultError::CorruptedCasObject {
                        hash: chunk_list_hash.clone(),
                        reason: format!("解析 ChunkList 失败：{e}"),
                    }
                })?;
                let mut hasher = blake3::Hasher::new();
                let mut out = File::create(dest_path)?;
                for desc in &chunk_list.chunks {
                    let chunk_bytes = self.read_verified_bytes(&desc.hash)?;
                    if chunk_bytes.len() as u32 != desc.raw_bytes {
                        return Err(VaultError::CorruptedCasObject {
                            hash: desc.hash.clone(),
                            reason: "分块长度与 ChunkList 描述不符".to_string(),
                        });
                    }
                    hasher.update(&chunk_bytes);
                    out.write_all(&chunk_bytes)?;
                }
                out.flush()?;
                let actual = hasher.finalize().to_hex().to_string();
                if actual != expected_content_hash || actual != chunk_list.full_content_hash {
                    let _ = fs::remove_file(dest_path);
                    return Err(VaultError::CorruptedCasObject {
                        hash: expected_content_hash.to_string(),
                        reason: format!("分块重组后整文件 BLAKE3 不匹配（实际 {actual}）"),
                    });
                }
            }
        }
        Ok(())
    }

    pub fn remove_object(&self, hash: &str) -> Result<bool, VaultError> {
        let path = self.object_path(hash)?;
        match fs::remove_file(&path) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(VaultError::Io(e)),
        }
    }

    pub fn collect_all_object_hashes(&self) -> Result<Vec<String>, VaultError> {
        let mut hashes = Vec::new();
        for entry in walkdir::WalkDir::new(&self.objects_root)
            .min_depth(2)
            .max_depth(2)
            .into_iter()
            .flatten()
        {
            if !entry.file_type().is_file() {
                continue;
            }
            if let Some(stem) = entry.path().file_stem().and_then(|s| s.to_str()) {
                if entry
                    .path()
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|e| e == "zst")
                    .unwrap_or(false)
                    && stem.len() == 64
                {
                    hashes.push(stem.to_string());
                }
            }
        }
        Ok(hashes)
    }
}
