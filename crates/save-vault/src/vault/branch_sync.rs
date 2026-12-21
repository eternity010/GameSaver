use super::{
    now_unix, validate_branch_name, BranchInfo, ConflictMergeRequest, SnapshotSummary,
    SyncRefRecord, SyncRemoteRecord, Vault,
};
use crate::cas::{CasObjectKind, ChunkList};
use crate::error::VaultError;
use crate::manifest::{ObjectStorageRef, SnapshotKind, SnapshotManifest, MANIFEST_FORMAT_VERSION};
use rusqlite::{params, OptionalExtension};
use std::collections::HashSet;

impl Vault {
    pub fn get_branch_tip(
        &self,
        game_id: &str,
        branch_name: &str,
    ) -> Result<Option<String>, VaultError> {
        let conn = self.conn.lock().unwrap();
        let tip: Option<String> = conn
            .query_row(
                "SELECT tip_snapshot_id FROM branches WHERE game_id = ?1 AND branch_name = ?2",
                params![game_id, branch_name],
                |r| r.get(0),
            )
            .optional()?;
        Ok(tip)
    }

    pub fn upsert_branch_tip(
        &self,
        game_id: &str,
        branch_name: &str,
        tip_snapshot_id: &str,
        is_conflict: bool,
    ) -> Result<(), VaultError> {
        validate_branch_name(branch_name)?;
        let now = now_unix();
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO branches (game_id, branch_name, tip_snapshot_id, is_conflict, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(game_id, branch_name) DO UPDATE SET
                tip_snapshot_id = excluded.tip_snapshot_id,
                is_conflict = excluded.is_conflict,
                updated_at = excluded.updated_at",
            params![
                game_id,
                branch_name,
                tip_snapshot_id,
                if is_conflict { 1i64 } else { 0i64 },
                now
            ],
        )?;
        Ok(())
    }

    pub fn rename_branch(
        &self,
        game_id: &str,
        old_branch: &str,
        new_branch: &str,
        clear_conflict: bool,
    ) -> Result<(), VaultError> {
        validate_branch_name(new_branch)?;
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM branches WHERE game_id = ?1 AND branch_name = ?2)",
            params![game_id, new_branch],
            |r| r.get(0),
        )?;
        if exists {
            return Err(VaultError::BranchAlreadyExists {
                game_id: game_id.to_string(),
                branch: new_branch.to_string(),
            });
        }
        let affected = if clear_conflict {
            tx.execute(
                "UPDATE branches SET branch_name = ?1, is_conflict = 0, updated_at = ?2
                 WHERE game_id = ?3 AND branch_name = ?4",
                params![new_branch, now_unix(), game_id, old_branch],
            )?
        } else {
            tx.execute(
                "UPDATE branches SET branch_name = ?1, updated_at = ?2
                 WHERE game_id = ?3 AND branch_name = ?4",
                params![new_branch, now_unix(), game_id, old_branch],
            )?
        };
        if affected == 0 {
            return Err(VaultError::BranchNotFound {
                game_id: game_id.to_string(),
                branch: old_branch.to_string(),
            });
        }
        tx.execute(
            "UPDATE games SET active_branch = ?1, updated_at = ?2
             WHERE game_id = ?3 AND active_branch = ?4",
            params![new_branch, now_unix(), game_id, old_branch],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn delete_branch(&self, game_id: &str, branch_name: &str) -> Result<(), VaultError> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "DELETE FROM branches WHERE game_id = ?1 AND branch_name = ?2",
            params![game_id, branch_name],
        )?;
        Ok(())
    }

    pub fn has_snapshot(&self, snapshot_id: &str) -> Result<bool, VaultError> {
        let conn = self.conn.lock().unwrap();
        let exists: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM snapshots WHERE snapshot_id = ?1)",
            params![snapshot_id],
            |r| r.get(0),
        )?;
        Ok(exists)
    }

    /// 读取 SQLite 中桥接维护后的父快照引用 `(parent_id, second_parent_id)`
    pub fn get_snapshot_parents(
        &self,
        snapshot_id: &str,
    ) -> Result<(Option<String>, Option<String>), VaultError> {
        let conn = self.conn.lock().unwrap();
        let pair = conn
            .query_row(
                "SELECT parent_id, second_parent_id FROM snapshots WHERE snapshot_id = ?1",
                params![snapshot_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        Ok(pair.unwrap_or((None, None)))
    }

    /// 收集指定快照在本地已入库的所有祖先节点集合（沿 parent_id + second_parent_id 广度遍历）
    pub fn snapshot_ancestors(&self, snapshot_id: &str) -> Result<HashSet<String>, VaultError> {
        let conn = self.conn.lock().unwrap();
        let mut visited = HashSet::new();
        let mut stack = vec![snapshot_id.to_string()];
        while let Some(curr) = stack.pop() {
            if !visited.insert(curr.clone()) {
                continue;
            }
            let parents: Option<(Option<String>, Option<String>)> = conn
                .query_row(
                    "SELECT parent_id, second_parent_id FROM snapshots WHERE snapshot_id = ?1",
                    params![curr],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if let Some((p1, p2)) = parents {
                if let Some(p) = p1 {
                    stack.push(p);
                }
                if let Some(p) = p2 {
                    stack.push(p);
                }
            }
        }
        Ok(visited)
    }

    /// 收集近期若干祖先快照 ID（沿 `parent_id` 与 `second_parent_id` 广度遍历，供远端 `.ref` 加速首轮 DAG 判定）
    pub fn recent_ancestors(
        &self,
        snapshot_id: &str,
        max_count: usize,
    ) -> Result<Vec<String>, VaultError> {
        let conn = self.conn.lock().unwrap();
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        let mut queue = std::collections::VecDeque::from([snapshot_id.to_string()]);
        seen.insert(snapshot_id.to_string());
        while let Some(id) = queue.pop_front() {
            if out.len() >= max_count {
                break;
            }
            let parents: Option<(Option<String>, Option<String>)> = conn
                .query_row(
                    "SELECT parent_id, second_parent_id FROM snapshots WHERE snapshot_id = ?1",
                    params![id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if let Some((p1, p2)) = parents {
                for p in [p1, p2].into_iter().flatten() {
                    if out.len() >= max_count {
                        break;
                    }
                    if seen.insert(p.clone()) {
                        out.push(p.clone());
                        queue.push_back(p);
                    }
                }
            }
        }
        Ok(out)
    }

    /// 判断 `ancestor_id` 是否是 `descendant_id` 的祖先（含相等）
    pub fn is_ancestor(
        &self,
        ancestor_id: &str,
        descendant_id: &str,
    ) -> Result<bool, VaultError> {
        if ancestor_id == descendant_id {
            return Ok(true);
        }
        Ok(self.snapshot_ancestors(descendant_id)?.contains(ancestor_id))
    }

    /// 寻找两个快照的最近共同祖先（LCA，基于深度优先最小步数）
    pub fn find_common_ancestor(
        &self,
        a_id: &str,
        b_id: &str,
    ) -> Result<Option<String>, VaultError> {
        let a_anc = self.snapshot_ancestors(a_id)?;
        let conn = self.conn.lock().unwrap();
        let mut queue = std::collections::VecDeque::from([b_id.to_string()]);
        let mut seen = HashSet::new();
        while let Some(curr) = queue.pop_front() {
            if !seen.insert(curr.clone()) {
                continue;
            }
            if a_anc.contains(&curr) {
                return Ok(Some(curr));
            }
            let parents: Option<(Option<String>, Option<String>)> = conn
                .query_row(
                    "SELECT parent_id, second_parent_id FROM snapshots WHERE snapshot_id = ?1",
                    params![curr],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if let Some((p1, p2)) = parents {
                if let Some(p) = p1 {
                    queue.push_back(p);
                }
                if let Some(p) = p2 {
                    queue.push_back(p);
                }
            }
        }
        Ok(None)
    }

    /// 列出快照所引用的全部 CAS 对象 `(hash, kind)`（展开 ChunkList 中的所有 Chunk）
    pub fn collect_snapshot_objects(
        &self,
        snapshot_id: &str,
    ) -> Result<Vec<(String, CasObjectKind)>, VaultError> {
        let manifest = self.get_snapshot_manifest(snapshot_id)?;
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for f in &manifest.files {
            match &f.storage {
                ObjectStorageRef::WholeFile { object_hash } => {
                    if seen.insert(object_hash.clone()) {
                        out.push((object_hash.clone(), CasObjectKind::WholeFile));
                    }
                }
                ObjectStorageRef::Chunked { chunk_list_hash, .. } => {
                    if seen.insert(chunk_list_hash.clone()) {
                        out.push((chunk_list_hash.clone(), CasObjectKind::ChunkList));
                    }
                    let raw = self.cas.read_verified_bytes(chunk_list_hash)?;
                    let list: ChunkList = postcard::from_bytes(&raw).map_err(|e| {
                        VaultError::CorruptedCasObject {
                            hash: chunk_list_hash.clone(),
                            reason: format!("解析 ChunkList 失败：{e}"),
                        }
                    })?;
                    for c in list.chunks {
                        if seen.insert(c.hash.clone()) {
                            out.push((c.hash, CasObjectKind::Chunk));
                        }
                    }
                }
            }
        }
        for r in &manifest.registries {
            if seen.insert(r.tree_hash.clone()) {
                out.push((r.tree_hash.clone(), CasObjectKind::RegistryTree));
            }
        }
        Ok(out)
    }

    /// 导入远端拉取的快照元数据到 SQLite（不修改当前工作区或 active_branch）
    pub fn import_remote_snapshot_manifest(
        &self,
        mut manifest: SnapshotManifest,
        note: Option<String>,
    ) -> Result<String, VaultError> {
        manifest.canonicalize();
        let snapshot_id = manifest.compute_snapshot_id()?;
        let manifest_blob = manifest.encode_compressed()?;
        let logical_bytes: u64 = manifest.files.iter().map(|f| f.size).sum();
        let file_count = manifest.files.len() as u32;
        let registry_count = manifest.registries.len() as u32;

        let conn = self.conn.lock().unwrap();
        // 仅在父快照也已在本地存在时写入外键（否则先置 NULL，待后续拓扑导入或自然孤立安全）
        let p1 = match &manifest.parent_id {
            Some(id) => {
                let exists: bool = conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM snapshots WHERE snapshot_id = ?1)",
                    params![id],
                    |r| r.get(0),
                )?;
                if exists { Some(id.clone()) } else { None }
            }
            None => None,
        };
        let p2 = match &manifest.second_parent_id {
            Some(id) => {
                let exists: bool = conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM snapshots WHERE snapshot_id = ?1)",
                    params![id],
                    |r| r.get(0),
                )?;
                if exists { Some(id.clone()) } else { None }
            }
            None => None,
        };

        conn.execute(
            "INSERT OR IGNORE INTO snapshots (
                snapshot_id, game_id, parent_id, second_parent_id, branch_name, kind,
                device_id, note, file_count, registry_count, logical_bytes, stored_bytes,
                manifest_blob, pinned, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 0, ?12, 0, ?13)",
            params![
                snapshot_id,
                manifest.game_id,
                p1,
                p2,
                manifest.branch_name,
                manifest.kind.as_str(),
                manifest.device_id,
                note,
                file_count as i64,
                registry_count as i64,
                logical_bytes as i64,
                manifest_blob,
                manifest.created_at
            ],
        )?;
        Ok(snapshot_id)
    }

    /// 创建双亲合并提交（`SnapshotKind::ConflictMerge`）：内容取自 `content_source_snapshot_id`，
    /// 同时保留 `parent_id` 与 `second_parent_id` 两条血缘，推进分支 tip 与 head。
    pub fn commit_conflict_merge_snapshot(
        &self,
        req: ConflictMergeRequest,
    ) -> Result<SnapshotSummary, VaultError> {
        let source_manifest = self.get_snapshot_manifest(&req.content_source_snapshot_id)?;
        let now = now_unix();
        let mut merged = SnapshotManifest {
            format_version: MANIFEST_FORMAT_VERSION,
            game_id: req.game_id.clone(),
            parent_id: Some(req.parent_id),
            second_parent_id: Some(req.second_parent_id),
            branch_name: req.branch_name.clone(),
            kind: SnapshotKind::ConflictMerge,
            device_id: req.device_id.clone(),
            created_at: now,
            files: source_manifest.files,
            registries: source_manifest.registries,
        };
        merged.canonicalize();
        let snapshot_id = merged.compute_snapshot_id()?;
        let manifest_blob = merged.encode_compressed()?;
        let logical_bytes: u64 = merged.files.iter().map(|f| f.size).sum();
        let file_count = merged.files.len() as u32;
        let registry_count = merged.registries.len() as u32;

        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT OR IGNORE INTO snapshots (
                snapshot_id, game_id, parent_id, second_parent_id, branch_name, kind,
                device_id, note, file_count, registry_count, logical_bytes, stored_bytes,
                manifest_blob, pinned, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 0, ?12, 0, ?13)",
            params![
                snapshot_id,
                req.game_id,
                merged.parent_id,
                merged.second_parent_id,
                req.branch_name,
                SnapshotKind::ConflictMerge.as_str(),
                req.device_id,
                req.note,
                file_count as i64,
                registry_count as i64,
                logical_bytes as i64,
                manifest_blob,
                now
            ],
        )?;
        tx.execute(
            "INSERT INTO branches (game_id, branch_name, tip_snapshot_id, is_conflict, updated_at)
             VALUES (?1, ?2, ?3, 0, ?4)
             ON CONFLICT(game_id, branch_name) DO UPDATE SET
                tip_snapshot_id = excluded.tip_snapshot_id,
                is_conflict = 0,
                updated_at = excluded.updated_at",
            params![req.game_id, req.branch_name, snapshot_id, now],
        )?;
        tx.execute(
            "UPDATE games SET active_branch = ?1, head_snapshot_id = ?2, updated_at = ?3 WHERE game_id = ?4",
            params![req.branch_name, snapshot_id, now, req.game_id],
        )?;
        tx.commit()?;

        Ok(SnapshotSummary {
            snapshot_id,
            game_id: req.game_id,
            parent_id: merged.parent_id,
            second_parent_id: merged.second_parent_id,
            branch_name: req.branch_name,
            kind: SnapshotKind::ConflictMerge,
            device_id: req.device_id,
            note: req.note,
            file_count,
            registry_count,
            logical_bytes,
            stored_bytes: 0,
            pinned: false,
            created_at: now,
        })
    }

    pub fn upsert_sync_remote(&self, rec: &SyncRemoteRecord) -> Result<(), VaultError> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO sync_remotes (remote_id, name, driver, config_encrypted, e2e_enabled, enabled)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(remote_id) DO UPDATE SET
                name = excluded.name,
                driver = excluded.driver,
                config_encrypted = excluded.config_encrypted,
                e2e_enabled = excluded.e2e_enabled,
                enabled = excluded.enabled",
            params![
                rec.remote_id,
                rec.name,
                rec.driver,
                rec.config_encrypted,
                if rec.e2e_enabled { 1i64 } else { 0i64 },
                if rec.enabled { 1i64 } else { 0i64 }
            ],
        )?;
        Ok(())
    }

    pub fn list_sync_remotes(&self) -> Result<Vec<SyncRemoteRecord>, VaultError> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT remote_id, name, driver, config_encrypted, e2e_enabled, enabled
             FROM sync_remotes ORDER BY name ASC",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(SyncRemoteRecord {
                    remote_id: r.get(0)?,
                    name: r.get(1)?,
                    driver: r.get(2)?,
                    config_encrypted: r.get(3)?,
                    e2e_enabled: r.get::<_, i64>(4)? != 0,
                    enabled: r.get::<_, i64>(5)? != 0,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn delete_sync_remote(&self, remote_id: &str) -> Result<(), VaultError> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM sync_refs WHERE remote_id = ?1", params![remote_id])?;
        tx.execute(
            "DELETE FROM sync_remotes WHERE remote_id = ?1",
            params![remote_id],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn upsert_sync_ref(
        &self,
        remote_id: &str,
        driver: &str,
        e2e_enabled: bool,
        game_id: &str,
        branch_name: &str,
        remote_tip_id: Option<&str>,
    ) -> Result<(), VaultError> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT OR IGNORE INTO sync_remotes (remote_id, name, driver, config_encrypted, e2e_enabled, enabled)
             VALUES (?1, ?1, ?2, X'', ?3, 1)",
            params![remote_id, driver, if e2e_enabled { 1i64 } else { 0i64 }],
        )?;
        tx.execute(
            "INSERT INTO sync_refs (remote_id, game_id, branch_name, remote_tip_id, last_synced_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(remote_id, game_id, branch_name) DO UPDATE SET
                remote_tip_id = excluded.remote_tip_id,
                last_synced_at = excluded.last_synced_at",
            params![remote_id, game_id, branch_name, remote_tip_id, now_unix()],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn list_sync_refs_for_game(
        &self,
        game_id: &str,
        branch_name: &str,
    ) -> Result<Vec<SyncRefRecord>, VaultError> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT sr.remote_id, COALESCE(r.name, sr.remote_id), COALESCE(r.driver, 'unknown'),
                    sr.game_id, sr.branch_name, sr.remote_tip_id, sr.last_synced_at
             FROM sync_refs sr
             LEFT JOIN sync_remotes r ON r.remote_id = sr.remote_id
             WHERE sr.game_id = ?1 AND sr.branch_name = ?2
             ORDER BY sr.last_synced_at DESC",
        )?;
        let rows = stmt
            .query_map(params![game_id, branch_name], |row| {
                Ok(SyncRefRecord {
                    remote_id: row.get(0)?,
                    remote_name: row.get(1)?,
                    remote_driver: row.get(2)?,
                    game_id: row.get(3)?,
                    branch_name: row.get(4)?,
                    remote_tip_id: row.get(5)?,
                    last_synced_at: row.get(6)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn create_branch(
        &self,
        game_id: &str,
        new_branch: &str,
        from_snapshot_id: Option<&str>,
    ) -> Result<(), VaultError> {
        validate_branch_name(new_branch)?;
        let game = self.get_game(game_id)?;
        let base_snapshot = match from_snapshot_id {
            Some(id) => {
                let _ = self.get_snapshot_manifest(id)?;
                id.to_string()
            }
            None => game
                .head_snapshot_id
                .ok_or_else(|| VaultError::SnapshotNotFound("当前游戏尚无任何基线快照".to_string()))?,
        };
        let now = now_unix();
        let conn = self.conn.lock().unwrap();
        let exists: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM branches WHERE game_id = ?1 AND branch_name = ?2)",
            params![game_id, new_branch],
            |r| r.get(0),
        )?;
        if exists {
            return Err(VaultError::BranchAlreadyExists {
                game_id: game_id.to_string(),
                branch: new_branch.to_string(),
            });
        }
        conn.execute(
            "INSERT INTO branches (game_id, branch_name, tip_snapshot_id, is_conflict, updated_at)
             VALUES (?1, ?2, ?3, 0, ?4)",
            params![game_id, new_branch, base_snapshot, now],
        )?;
        Ok(())
    }

    pub fn list_branches(&self, game_id: &str) -> Result<Vec<BranchInfo>, VaultError> {
        let game = self.get_game(game_id)?;
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT game_id, branch_name, tip_snapshot_id, is_conflict, updated_at
             FROM branches WHERE game_id = ?1 ORDER BY branch_name ASC",
        )?;
        let rows = stmt
            .query_map(params![game_id], |row| {
                let name: String = row.get(1)?;
                Ok(BranchInfo {
                    game_id: row.get(0)?,
                    is_active: name == game.active_branch,
                    branch_name: name,
                    tip_snapshot_id: row.get(2)?,
                    is_conflict: row.get::<_, i64>(3)? != 0,
                    updated_at: row.get(4)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

}
