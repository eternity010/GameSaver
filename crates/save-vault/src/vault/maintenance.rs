use super::{GcReport, RetentionPolicy, ScrubReport, Vault};
use crate::cas::ChunkList;
use crate::error::VaultError;
use crate::manifest::{ObjectStorageRef, SnapshotKind, SnapshotManifest};
use rusqlite::params;
use std::collections::{HashMap, HashSet};
use std::fs;

impl Vault {
    pub fn prune_and_gc(&self, policy: RetentionPolicy) -> Result<GcReport, VaultError> {
        // 排他持有 CAS GC 写锁跨越 Mark -> SQLite COMMIT -> Sweep，杜绝并发快照/导入对象被误删
        let _gc_write = self.cas_gc_lock.write().unwrap();
        let (pruned_snapshots, live_hashes) = {
            let mut conn = self.conn.lock().unwrap();
            let tx = conn.transaction()?;

            // 收集所有绝对受保护的快照 ID（当前 head、所有分支 tip、云端最新同步锚点、pinned=1、pending_operations 引用）
            let mut protected_ids: HashSet<String> = HashSet::new();
            {
                let mut stmt = tx.prepare(
                    "SELECT head_snapshot_id FROM games WHERE head_snapshot_id IS NOT NULL
                     UNION
                     SELECT tip_snapshot_id FROM branches
                     UNION
                     SELECT remote_tip_id FROM sync_refs WHERE remote_tip_id IS NOT NULL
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

            // 删除前逐个做 DAG 父链桥接（A -> B -> C 删 B 时把 C.parent_id 接回 A），
            // 严禁依赖 ON DELETE SET NULL 斩断祖先血缘导致云端误判分叉冲突！
            for sid in &to_delete {
                let parent_id: Option<String> = tx
                    .query_row(
                        "SELECT parent_id FROM snapshots WHERE snapshot_id = ?1",
                        params![sid],
                        |r| r.get(0),
                    )
                    .ok()
                    .flatten();
                tx.execute(
                    "UPDATE snapshots SET parent_id = ?1 WHERE parent_id = ?2",
                    params![parent_id, sid],
                )?;
                tx.execute(
                    "UPDATE snapshots
                     SET second_parent_id = CASE WHEN parent_id = ?1 THEN NULL ELSE ?1 END
                     WHERE second_parent_id = ?2",
                    params![parent_id, sid],
                )?;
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

            // 合并仍在并发下载/导入中的在途 CAS 对象哈希，防止跨 await 导入对象在写入 manifest 前被清扫
            {
                let inflight = self.inflight_cas_hashes.lock().unwrap();
                live_hashes.extend(inflight.keys().cloned());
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

    /// 启动自愈：修复旧版热备剪枝造成的同分支孤立父链，并清理同设备误生成的伪自冲突分支（不触碰真正的多机冲突分支）。
    pub fn repair_pruned_dag_and_self_conflicts(
        &self,
        own_device_id: &str,
    ) -> Result<usize, VaultError> {
        let own_slug: String = own_device_id
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let own_conflict_prefix = format!("conflict/{own_slug}-");

        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let mut repaired = 0usize;

        // 1. 按 (game_id, branch_name) 升序修复被旧版 ON DELETE SET NULL 斩断的同设备 parent_id
        let rows: Vec<(String, String, String, Option<String>, String)> = {
            let mut stmt = tx.prepare(
                "SELECT snapshot_id, game_id, branch_name, parent_id, device_id
                 FROM snapshots
                 ORDER BY game_id ASC, branch_name ASC, created_at ASC, rowid ASC",
            )?;
            let collected = stmt
                .query_map([], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            collected
        };

        let mut prev_by_branch: HashMap<(String, String), (String, String)> = HashMap::new();
        for (sid, gid, branch, parent_id, dev_id) in rows {
            let key = (gid, branch);
            if parent_id.is_none() {
                if let Some((prev_sid, prev_dev)) = prev_by_branch.get(&key) {
                    if dev_id == own_device_id && prev_dev == own_device_id && prev_sid != &sid {
                        tx.execute(
                            "UPDATE snapshots SET parent_id = ?1 WHERE snapshot_id = ?2",
                            params![prev_sid, sid],
                        )?;
                        repaired += 1;
                    }
                }
            }
            prev_by_branch.insert(key, (sid, dev_id));
        }

        // 2. 删除本机误生成的伪自冲突分支（保留所有其他设备的真多机冲突分支）
        let self_conflicts: Vec<(String, String)> = {
            let mut stmt = tx.prepare(
                "SELECT b.game_id, b.branch_name
                 FROM branches b
                 JOIN games g ON g.game_id = b.game_id
                 WHERE b.is_conflict = 1 AND g.active_branch != b.branch_name",
            )?;
            let collected = stmt
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
                .collect::<Result<Vec<_>, _>>()?;
            collected
        };
        for (gid, branch_name) in self_conflicts {
            if branch_name.starts_with(&own_conflict_prefix) {
                tx.execute(
                    "DELETE FROM branches WHERE game_id = ?1 AND branch_name = ?2",
                    params![gid, branch_name],
                )?;
                repaired += 1;
            }
        }

        tx.commit()?;
        Ok(repaired)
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
