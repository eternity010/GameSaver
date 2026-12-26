use crate::storage::RemoteEntry;
use std::collections::HashMap;
use std::time::{Duration, Instant};
use tokio::sync::RwLock;

const FS_ID_CACHE_TTL: Duration = Duration::from_secs(15);
const FS_ID_CACHE_MAX_ENTRIES: usize = 4_096;

/// 短 TTL 的百度网盘 `full_path -> (fs_id, RemoteEntry)` 缓存。
///
/// `list_dir_all` 已返回目录下每个文件的 `fs_id`，紧随其后的 `head` / `read`（`filemetas`）
/// 可直接复用，避免每次读取小文件都重复发起整目录 `xpan/file?method=list` 往返；
/// 任何本地 `write` / `delete` 或远端 `NotFound` 都会立即失效对应路径。
pub(super) struct BaiduFsIdCache {
    entries: RwLock<HashMap<String, (u64, RemoteEntry, Instant)>>,
}

impl BaiduFsIdCache {
    pub(super) fn new() -> Self {
        Self {
            entries: RwLock::new(HashMap::new()),
        }
    }

    pub(super) async fn get(&self, full_path: &str) -> Option<(u64, RemoteEntry)> {
        let guard = self.entries.read().await;
        let (fs_id, entry, cached_at) = guard.get(full_path)?;
        if cached_at.elapsed() < FS_ID_CACHE_TTL {
            Some((*fs_id, entry.clone()))
        } else {
            None
        }
    }

    pub(super) async fn insert_batch(&self, items: Vec<(String, u64, RemoteEntry)>) {
        if items.is_empty() {
            return;
        }
        let now = Instant::now();
        let mut guard = self.entries.write().await;
        if guard.len().saturating_add(items.len()) > FS_ID_CACHE_MAX_ENTRIES {
            guard.retain(|_, (_, _, ts)| ts.elapsed() < FS_ID_CACHE_TTL);
            if guard.len().saturating_add(items.len()) > FS_ID_CACHE_MAX_ENTRIES {
                guard.clear();
            }
        }
        for (full_path, fs_id, entry) in items {
            if fs_id != 0 {
                guard.insert(full_path, (fs_id, entry, now));
            }
        }
    }

    pub(super) async fn invalidate(&self, full_path: &str) {
        self.entries.write().await.remove(full_path);
    }
}
