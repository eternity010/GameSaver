use crate::types::{now_unix, BodyArchiveError, RemoteBodyGameGroup, RemoteBodyManifest};
use crate::{BodyArchiveService, BODIES_PREFIX};
use gamesaver_sync_engine::SyncError;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::Arc;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

pub(crate) const STORE_INDEX_FILE: &str = "_store_index.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RemoteBodyStoreIndex {
    format_version: u32,
    updated_at: i64,
    groups: Vec<RemoteBodyGameGroup>,
}

fn store_index_remote_path() -> String {
    format!("{BODIES_PREFIX}/{STORE_INDEX_FILE}")
}

fn build_group_from_versions(mut versions: Vec<RemoteBodyManifest>) -> Option<RemoteBodyGameGroup> {
    versions.sort_by_key(|b| std::cmp::Reverse(b.created_at));
    let latest = versions.first()?;
    Some(RemoteBodyGameGroup {
        game_id: latest.game_id.clone(),
        display_name: latest.display_name.clone(),
        executable_rel: latest.executable_rel.clone(),
        latest_version_id: latest.version_id.clone(),
        latest_archive_bytes: latest.archive_bytes,
        latest_total_raw_bytes: latest.total_raw_bytes,
        latest_file_count: latest.file_count,
        latest_created_at: latest.created_at,
        versions,
    })
}

impl BodyArchiveService {
    /// 读取云端本体商店聚合索引：
    /// - 常规路径优先读取单文件 `gamesaver-v2/bodies/_store_index.json`（$O(1)$ 请求，不随游戏数膨胀）；
    /// - 首次升级尚未生成索引或 `force_rebuild = true` 时，使用有限并发扫描全部子目录并自动回写索引。
    pub async fn list_all_remote_bodies_fast(
        &self,
        force_rebuild: bool,
    ) -> Result<Vec<RemoteBodyGameGroup>, BodyArchiveError> {
        if !force_rebuild {
            if let Ok(Some(groups)) = self.try_read_store_index().await {
                return Ok(groups);
            }
        }
        let groups = self.scan_all_remote_bodies_concurrent().await?;
        let _ = self.write_store_index(&groups).await;
        Ok(groups)
    }

    async fn try_read_store_index(&self) -> Result<Option<Vec<RemoteBodyGameGroup>>, BodyArchiveError> {
        let path = store_index_remote_path();
        let wire = match self.storage.read(&path).await {
            Ok(b) => b,
            Err(SyncError::NotFound(_)) => return Ok(None),
            Err(_) => return Ok(None),
        };
        let Ok(plain) = self.codec.decode(&path, &wire) else {
            return Ok(None);
        };
        let Ok(mut idx) = serde_json::from_slice::<RemoteBodyStoreIndex>(&plain) else {
            return Ok(None);
        };
        idx.groups.sort_by_key(|g| std::cmp::Reverse(g.latest_created_at));
        Ok(Some(idx.groups))
    }

    async fn write_store_index(&self, groups: &[RemoteBodyGameGroup]) -> Result<(), BodyArchiveError> {
        let path = store_index_remote_path();
        let doc = RemoteBodyStoreIndex {
            format_version: 1,
            updated_at: now_unix(),
            groups: groups.to_vec(),
        };
        let raw = serde_json::to_vec(&doc)?;
        let wire = self.codec.encode(&path, &raw)?;
        self.storage.write(&path, wire).await?;
        Ok(())
    }

    async fn scan_all_remote_bodies_concurrent(
        &self,
    ) -> Result<Vec<RemoteBodyGameGroup>, BodyArchiveError> {
        let entries = match self.storage.list(BODIES_PREFIX).await {
            Ok(v) => v,
            Err(SyncError::NotFound(_)) => return Ok(Vec::new()),
            Err(e) => return Err(BodyArchiveError::Sync(e)),
        };

        let mut seen = HashSet::new();
        let mut game_ids = Vec::new();
        let prefix_slash = format!("{BODIES_PREFIX}/");
        for e in entries {
            let trimmed = e.path.trim_end_matches('/');
            let Some(rest) = trimmed.strip_prefix(&prefix_slash) else {
                continue;
            };
            let Some(gid) = rest.split('/').next().filter(|s| !s.is_empty()) else {
                continue;
            };
            if gid == STORE_INDEX_FILE || gid.starts_with('.') {
                continue;
            }
            if seen.insert(gid.to_string()) {
                game_ids.push(gid.to_string());
            }
        }

        if game_ids.is_empty() {
            return Ok(Vec::new());
        }

        let concurrency = self.storage.capabilities().max_concurrency.clamp(2, 4);
        let sem = Arc::new(Semaphore::new(concurrency));
        let mut join_set = JoinSet::new();

        for gid in game_ids {
            let storage = self.storage.clone();
            let codec = self.codec.clone();
            let permit_sem = sem.clone();
            join_set.spawn(async move {
                let _permit = permit_sem.acquire_owned().await.ok()?;
                let dir = format!("{BODIES_PREFIX}/{gid}");
                let entries = match storage.list(&dir).await {
                    Ok(v) => v,
                    Err(_) => return None,
                };
                let mut versions = Vec::new();
                for e in entries {
                    if e.is_dir || !e.path.ends_with(".manifest.json") {
                        continue;
                    }
                    let Ok(wire) = storage.read(&e.path).await else {
                        continue;
                    };
                    let Ok(plain) = codec.decode(&e.path, &wire) else {
                        continue;
                    };
                    if let Ok(manifest) = serde_json::from_slice::<RemoteBodyManifest>(&plain) {
                        versions.push(manifest);
                    }
                }
                build_group_from_versions(versions)
            });
        }

        let mut groups = Vec::new();
        while let Some(res) = join_set.join_next().await {
            if let Ok(Some(group)) = res {
                groups.push(group);
            }
        }
        groups.sort_by_key(|g| std::cmp::Reverse(g.latest_created_at));
        Ok(groups)
    }

    /// 上传新本体版本后增量更新 `_store_index.json`（失败不阻塞主上传结果）
    pub(crate) async fn upsert_store_index_manifest(&self, manifest: &RemoteBodyManifest) {
        let mut groups = match self.try_read_store_index().await {
            Ok(Some(g)) => g,
            _ => match self.scan_all_remote_bodies_concurrent().await {
                Ok(g) => g,
                Err(_) => return,
            },
        };
        let mut versions = groups
            .iter()
            .position(|g| g.game_id == manifest.game_id)
            .map(|idx| groups.remove(idx).versions)
            .unwrap_or_default();
        versions.retain(|v| v.version_id != manifest.version_id);
        versions.push(manifest.clone());
        if let Some(updated) = build_group_from_versions(versions) {
            groups.push(updated);
        }
        groups.sort_by_key(|g| std::cmp::Reverse(g.latest_created_at));
        let _ = self.write_store_index(&groups).await;
    }

    /// 删除云端版本后同步摘除 `_store_index.json` 对应条目
    pub(crate) async fn remove_from_store_index(&self, game_id: &str, version_id: &str) {
        let Ok(Some(mut groups)) = self.try_read_store_index().await else {
            return;
        };
        if let Some(idx) = groups.iter().position(|g| g.game_id == game_id) {
            let mut versions = groups.remove(idx).versions;
            versions.retain(|v| v.version_id != version_id);
            if let Some(updated) = build_group_from_versions(versions) {
                groups.push(updated);
            }
            groups.sort_by_key(|g| std::cmp::Reverse(g.latest_created_at));
            let _ = self.write_store_index(&groups).await;
        }
    }
}
