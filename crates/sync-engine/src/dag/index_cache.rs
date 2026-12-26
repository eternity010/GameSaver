use crate::pack::{decode_pack_index, PackIndex};
use std::fs;
use std::path::{Path, PathBuf};

/// 本地不可变远端 `.idx` 索引磁盘缓存。
///
/// Packfile 索引按内容哈希 `{pack_hash}.idx` 寻址且永不修改；首次从远端读取或本机上传时写入
/// `<vault_root>/sync-cache/pack-indices/<pack_hash>.idx`，后续增量同步无需重复下载历史索引。
fn index_cache_path(vault_root: &Path, pack_hash: &str) -> Option<PathBuf> {
    if pack_hash.len() != 64 || !pack_hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(
        vault_root
            .join("sync-cache")
            .join("pack-indices")
            .join(format!("{pack_hash}.idx")),
    )
}

pub(super) fn load_cached_pack_index(vault_root: &Path, pack_hash: &str) -> Option<PackIndex> {
    let path = index_cache_path(vault_root, pack_hash)?;
    let raw = fs::read(&path).ok()?;
    let idx = decode_pack_index(&raw).ok()?;
    if idx.pack_hash == pack_hash {
        Some(idx)
    } else {
        let _ = fs::remove_file(&path);
        None
    }
}

pub(super) fn store_cached_pack_index(vault_root: &Path, pack_hash: &str, raw_idx_bytes: &[u8]) {
    let Some(path) = index_cache_path(vault_root, pack_hash) else {
        return;
    };
    if path.is_file() {
        return;
    }
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let tmp = path.with_extension(format!("idx.tmp.{}", uuid::Uuid::new_v4()));
    if fs::write(&tmp, raw_idx_bytes).is_ok() && fs::rename(&tmp, &path).is_err() {
        let _ = fs::remove_file(&tmp);
    }
}
