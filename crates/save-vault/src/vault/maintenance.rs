use super::{GcReport, RetentionPolicy, ScrubReport, Vault};
use crate::cas::ChunkList;
use crate::error::VaultError;
use crate::manifest::{ObjectStorageRef, SnapshotKind, SnapshotManifest};
use rusqlite::params;
use std::collections::{HashMap, HashSet};
use std::fs;

impl Vault {
    pub fn prune_and_gc(&self, policy: RetentionPolicy) -> Result<GcReport, VaultError> {
        let (pruned_snapshots, live_hashes) = {
            let mut conn = self.conn.lock().unwrap();
            let tx = conn.transaction()?;

            // 收集所有绝对受保护的快照 ID（当前 head、所有分支 tip、pinned=1、pending_operations 引用）
            let mut protected_ids: HashSet<String> = HashSet::new();
            {
                let mut stmt = tx.prepare(
                    "SELECT head_snapshot_id FROM games WHERE head_snapshot_id IS NOT NULL
                     UNION
                     SELECT tip_snapshot_id FROM branches
                     UNION
                     SELECT snapshot_id FROM snapshots WHERE pinned = 1
                     UNION
                     SELECT pre_snapshot_id FROM pending_operations
                     UNION
                     SELECT target_snapshot FROM pending_operations",
                )?;
                for row in stmt.query_map([], |r| r.get::<_, String>(0))? {
                    protected_ids.insert(row?);
                }
            }

            // 扫描全部快照按 (game_id, branch_name) 分组剪枝
            let mut to_delete: Vec<String> = Vec::new();
            let mut by_game_autosave: HashMap<String, Vec<String>> = HashMap::new();
            let mut by_game_branch_regular: HashMap<(String, String), Vec<String>> = HashMap::new();
            {
                let mut stmt = tx.prepare(
                    "SELECT snapshot_id, game_id, branch_name, kind
                     FROM snapshots ORDER BY created_at DESC, rowid DESC",
                )?;
                let rows = stmt.query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                    ))
                })?;
                for row in rows {
                    let (sid, gid, branch, kind) = row?;
                    if protected_ids.contains(&sid) {
                        continue;
                    }
                    if kind == SnapshotKind::Autosave.as_str() {
                        by_game_autosave.entry(gid).or_default().push(sid);
                    } else {
                        by_game_branch_regular
                            .entry((gid, branch))
                            .or_default()
                            .push(sid);
                    }
                }
            }

            for (_, ids) in by_game_autosave {
                if ids.len() > policy.keep_autosaves_per_game {
                    to_delete.extend(ids.into_iter().skip(policy.keep_autosaves_per_game));
                }
            }
            for (_, ids) in by_game_branch_regular {
                if ids.len() > policy.keep_versions_per_branch {
                    to_delete.extend(ids.into_iter().skip(policy.keep_versions_per_branch));
                }
            }

            for sid in &to_delete {
                tx.execute("DELETE FROM snapshots WHERE snapshot_id = ?1", params![sid])?;
            }

            // 统计剩余全部存活快照实际引用的 CAS 对象集合（Mark Phase）
            let mut live_hashes: HashSet<String> = HashSet::new();
            {
                let mut stmt = tx.prepare("SELECT manifest_blob FROM snapshots")?;
                let blobs = stmt.query_map([], |r| r.get::<_, Vec<u8>>(0))?;
                for blob in blobs {
                    let manifest = SnapshotManifest::decode_compressed(&blob?)?;
                    self.collect_manifest_live_hashes(&manifest, &mut live_hashes)?;
                }
            }

            // 从 cas_objects 表清理零引用元数据
            let all_db_hashes: Vec<String> = {
                let mut stmt = tx.prepare("SELECT object_hash FROM cas_objects")?;
                let collected = stmt
                    .query_map([], |r| r.get::<_, String>(0))?
                    .collect::<Result<Vec<_>, _>>()?;
                collected
            };
            for h in all_db_hashes {
                if !live_hashes.contains(&h) {
                    tx.execute("DELETE FROM cas_objects WHERE object_hash = ?1", params![h])?;
                }
            }

            // 先 COMMIT 数据库事务，确保绝不出现“清单引用已删对象”
            tx.commit()?;
            (to_delete.len(), live_hashes)
        };

        // Sweep Phase（严格发生在 SQLite COMMIT 之后）
        let disk_hashes = self.cas.collect_all_object_hashes()?;
        let mut removed_cas_objects = 0usize;
        let mut reclaimed_bytes = 0u64;
        for hash in disk_hashes {
            if !live_hashes.contains(&hash) {
                if let Ok(path) = self.cas.object_path(&hash) {
                    let size = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                    if self.cas.remove_object(&hash)? {
                        removed_cas_objects += 1;
                        reclaimed_bytes += size;
                    }
                }
            }
        }

        Ok(GcReport {
            pruned_snapshots,
            removed_cas_objects,
            reclaimed_bytes,
        })
    }

    /// 完整性巡检：校验指定游戏或全库所有快照引用的全部 CAS 对象存在且 BLAKE3 无比特翻转
    pub fn scrub_verify(&self, game_id: Option<&str>) -> Result<ScrubReport, VaultError> {
        let blobs: Vec<Vec<u8>> = {
            let conn = self.conn.lock().unwrap();
            if let Some(gid) = game_id {
                let mut stmt = conn.prepare("SELECT manifest_blob FROM snapshots WHERE game_id = ?1")?;
                let collected = stmt
                    .query_map(params![gid], |r| r.get::<_, Vec<u8>>(0))?
                    .collect::<Result<Vec<_>, _>>()?;
                collected
            } else {
                let mut stmt = conn.prepare("SELECT manifest_blob FROM snapshots")?;
                let collected = stmt
                    .query_map([], |r| r.get::<_, Vec<u8>>(0))?
                    .collect::<Result<Vec<_>, _>>()?;
                collected
            }
        };

        let mut unique_hashes: HashSet<String> = HashSet::new();
        let mut chunk_lists: Vec<String> = Vec::new();
        for blob in &blobs {
            let manifest = SnapshotManifest::decode_compressed(blob)?;
            for f in &manifest.files {
                match &f.storage {
                    ObjectStorageRef::WholeFile { object_hash } => {
                        unique_hashes.insert(object_hash.clone());
                    }
                    ObjectStorageRef::Chunked { chunk_list_hash, .. } => {
                        unique_hashes.insert(chunk_list_hash.clone());
                        chunk_lists.push(chunk_list_hash.clone());
                    }
                }
            }
            for r in &manifest.registries {
                unique_hashes.insert(r.tree_hash.clone());
            }
        }

        let mut checked_objects = 0usize;
        let mut corrupted_objects = Vec::new();
        let mut missing_objects = Vec::new();

        // 先校验顶层对象与 ChunkList，再展开校验所有子 chunk
        let mut extra_chunks = HashSet::new();
        for cl_hash in chunk_lists {
            if let Ok(raw) = self.cas.read_verified_bytes(&cl_hash) {
                if let Ok(list) = postcard::from_bytes::<ChunkList>(&raw) {
                    for c in list.chunks {
                        extra_chunks.insert(c.hash);
                    }
                }
            }
        }
        unique_hashes.extend(extra_chunks);

        for hash in unique_hashes {
            checked_objects += 1;
            match self.cas.read_verified_bytes(&hash) {
                Ok(_) => {}
                Err(VaultError::MissingCasObject(_)) => missing_objects.push(hash),
                Err(VaultError::CorruptedCasObject { .. }) => corrupted_objects.push(hash),
                Err(e) => return Err(e),
            }
        }

        corrupted_objects.sort();
        missing_objects.sort();

        Ok(ScrubReport {
            checked_snapshots: blobs.len(),
            checked_objects,
            corrupted_objects,
            missing_objects,
        })
    }

    fn collect_manifest_live_hashes(
        &self,
        manifest: &SnapshotManifest,
        out: &mut HashSet<String>,
    ) -> Result<(), VaultError> {
        for f in &manifest.files {
            match &f.storage {
                ObjectStorageRef::WholeFile { object_hash } => {
                    out.insert(object_hash.clone());
                }
                ObjectStorageRef::Chunked { chunk_list_hash, .. } => {
                    out.insert(chunk_list_hash.clone());
                    if let Ok(raw) = self.cas.read_verified_bytes(chunk_list_hash) {
                        if let Ok(list) = postcard::from_bytes::<ChunkList>(&raw) {
                            for c in list.chunks {
                                out.insert(c.hash);
                            }
                        }
                    }
                }
            }
        }
        for r in &manifest.registries {
            out.insert(r.tree_hash.clone());
        }
        Ok(())
    }

}
