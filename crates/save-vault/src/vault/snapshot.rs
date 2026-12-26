use super::{
    now_unix, row_to_snapshot_summary, CommitSnapshotRequest, GameRecord, SnapshotSummary, Vault,
    WorkspaceDiff,
};
use crate::cas::{CasObjectKind, StoredObjectMeta};
use crate::error::VaultError;
use crate::manifest::{
    compute_manifest_diff, ManifestFileEntry, ManifestRegistryEntry, ObjectStorageRef,
    SnapshotDiff, SnapshotKind, SnapshotManifest, MANIFEST_FORMAT_VERSION,
};
use gamesaver_rule_engine::{
    CompiledFileScopeMatcher, FileScopePolicy, FileScopeRule, SaveRuleDocument, ScopeRule,
};
use rusqlite::{params, OptionalExtension};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;
use walkdir::WalkDir;

impl Vault {
    pub fn commit_snapshot(
        &self,
        req: CommitSnapshotRequest,
    ) -> Result<Option<SnapshotSummary>, VaultError> {
        self.commit_snapshot_internal(req, true)
    }

    pub(super) fn commit_snapshot_internal(
        &self,
        req: CommitSnapshotRequest,
        advance_branch_tip: bool,
    ) -> Result<Option<SnapshotSummary>, VaultError> {
        let _gc_guard = self.cas_gc_lock.read().unwrap();
        let game = self.get_game(&req.game_id)?;
        let rule = self.get_active_rule(&req.game_id)?;

        let head_manifest = match &game.head_snapshot_id {
            Some(id) => Some(self.get_snapshot_manifest(id)?),
            None => None,
        };

        let scanned = self.capture_workspace_into_cas(&game, &rule, true)?;

        let mut manifest = SnapshotManifest {
            format_version: MANIFEST_FORMAT_VERSION,
            game_id: game.game_id.clone(),
            parent_id: game.head_snapshot_id.clone(),
            second_parent_id: None,
            branch_name: game.active_branch.clone(),
            kind: req.kind,
            device_id: req.device_id.clone(),
            created_at: now_unix(),
            files: scanned.files,
            registries: scanned.registries,
        };
        manifest.canonicalize();

        if req.skip_if_unchanged {
            if let Some(prev) = &head_manifest {
                if prev.content_fingerprint() == manifest.content_fingerprint() {
                    return Ok(None);
                }
            }
        }

        let snapshot_id = manifest.compute_snapshot_id()?;
        let manifest_blob = manifest.encode_compressed()?;
        let logical_bytes: u64 = manifest.files.iter().map(|f| f.size).sum();
        let stored_bytes: u64 = scanned
            .touched_objects
            .iter()
            .filter(|o| o.newly_written)
            .map(|o| o.stored_bytes)
            .sum();
        let file_count = manifest.files.len() as u32;
        let registry_count = manifest.registries.len() as u32;
        let now = manifest.created_at;

        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;

        for obj in &scanned.touched_objects {
            tx.execute(
                "INSERT INTO cas_objects (object_hash, kind, raw_bytes, stored_bytes, ref_count, created_at)
                 VALUES (?1, ?2, ?3, ?4, 1, ?5)
                 ON CONFLICT(object_hash) DO UPDATE SET ref_count = ref_count + 1",
                params![
                    obj.object_hash,
                    obj.kind.as_str(),
                    obj.raw_bytes as i64,
                    obj.stored_bytes as i64,
                    now
                ],
            )?;
        }

        tx.execute(
            "INSERT OR IGNORE INTO snapshots (
                snapshot_id, game_id, parent_id, second_parent_id, branch_name, kind,
                device_id, note, file_count, registry_count, logical_bytes, stored_bytes,
                manifest_blob, pinned, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
            params![
                snapshot_id,
                game.game_id,
                manifest.parent_id,
                manifest.second_parent_id,
                manifest.branch_name,
                manifest.kind.as_str(),
                manifest.device_id,
                req.note,
                file_count as i64,
                registry_count as i64,
                logical_bytes as i64,
                stored_bytes as i64,
                manifest_blob,
                if req.pinned { 1i64 } else { 0i64 },
                now
            ],
        )?;

        if advance_branch_tip {
            tx.execute(
                "INSERT INTO branches (game_id, branch_name, tip_snapshot_id, is_conflict, updated_at)
                 VALUES (?1, ?2, ?3, 0, ?4)
                 ON CONFLICT(game_id, branch_name) DO UPDATE SET
                    tip_snapshot_id = excluded.tip_snapshot_id,
                    updated_at = excluded.updated_at",
                params![game.game_id, game.active_branch, snapshot_id, now],
            )?;
            tx.execute(
                "UPDATE games SET head_snapshot_id = ?1, updated_at = ?2 WHERE game_id = ?3",
                params![snapshot_id, now, game.game_id],
            )?;
        }

        tx.commit()?;

        Ok(Some(SnapshotSummary {
            snapshot_id,
            game_id: game.game_id,
            parent_id: manifest.parent_id,
            second_parent_id: manifest.second_parent_id,
            branch_name: manifest.branch_name,
            kind: manifest.kind,
            device_id: manifest.device_id,
            note: req.note,
            file_count,
            registry_count,
            logical_bytes,
            stored_bytes,
            pinned: req.pinned,
            created_at: now,
        }))
    }

    /// 安全撤销刚写入且尚未被其它分支引用的当前 Head 快照（用于局内热备防撕裂回滚）
    pub fn discard_head_snapshot(
        &self,
        game_id: &str,
        snapshot_id: &str,
    ) -> Result<bool, VaultError> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;

        let head_id: Option<String> = tx
            .query_row(
                "SELECT head_snapshot_id FROM games WHERE game_id = ?1",
                params![game_id],
                |row| row.get(0),
            )
            .optional()?
            .flatten();
        if head_id.as_deref() != Some(snapshot_id) {
            return Ok(false);
        }

        let snap_row: Option<(Option<String>, String, i64)> = tx
            .query_row(
                "SELECT parent_id, branch_name, pinned FROM snapshots WHERE snapshot_id = ?1 AND game_id = ?2",
                params![snapshot_id, game_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        let Some((parent_id, branch_name, pinned)) = snap_row else {
            return Ok(false);
        };
        if pinned != 0 {
            return Ok(false);
        }

        let other_branch_refs: i64 = tx.query_row(
            "SELECT COUNT(1) FROM branches WHERE game_id = ?1 AND tip_snapshot_id = ?2 AND branch_name != ?3",
            params![game_id, snapshot_id, branch_name],
            |row| row.get(0),
        )?;
        if other_branch_refs > 0 {
            return Ok(false);
        }

        let now = now_unix();
        if let Some(prev) = &parent_id {
            tx.execute(
                "UPDATE branches SET tip_snapshot_id = ?1, updated_at = ?2
                 WHERE game_id = ?3 AND branch_name = ?4 AND tip_snapshot_id = ?5",
                params![prev, now, game_id, branch_name, snapshot_id],
            )?;
        } else {
            tx.execute(
                "DELETE FROM branches WHERE game_id = ?1 AND branch_name = ?2 AND tip_snapshot_id = ?3",
                params![game_id, branch_name, snapshot_id],
            )?;
        }

        tx.execute(
            "UPDATE games SET head_snapshot_id = ?1, updated_at = ?2
             WHERE game_id = ?3 AND head_snapshot_id = ?4",
            params![parent_id, now, game_id, snapshot_id],
        )?;
        tx.execute(
            "DELETE FROM snapshots WHERE snapshot_id = ?1",
            params![snapshot_id],
        )?;
        tx.commit()?;
        Ok(true)
    }

    /// 只读比对工作区相对 `head_snapshot` 的增量差异（绝不向 CAS 写入任何对象）
    pub fn inspect_workspace_diff(&self, game_id: &str) -> Result<WorkspaceDiff, VaultError> {
        let game = self.get_game(game_id)?;
        let rule = self.get_active_rule(game_id)?;
        let head_manifest = match &game.head_snapshot_id {
            Some(id) => Some(self.get_snapshot_manifest(id)?),
            None => None,
        };
        let scanned = self.capture_workspace_into_cas(&game, &rule, false)?;
        let mut live = SnapshotManifest {
            format_version: MANIFEST_FORMAT_VERSION,
            game_id: game.game_id.clone(),
            parent_id: game.head_snapshot_id.clone(),
            second_parent_id: None,
            branch_name: game.active_branch.clone(),
            kind: SnapshotKind::Manual,
            device_id: "local".to_string(),
            created_at: now_unix(),
            files: scanned.files,
            registries: scanned.registries,
        };
        live.canonicalize();
        let diff = compute_manifest_diff(head_manifest.as_ref(), &live);
        Ok(WorkspaceDiff {
            game_id: game.game_id,
            head_snapshot_id: game.head_snapshot_id,
            has_changes: !diff.is_empty(),
            diff,
        })
    }

    pub fn diff_snapshots(&self, from_id: &str, to_id: &str) -> Result<SnapshotDiff, VaultError> {
        let from_m = self.get_snapshot_manifest(from_id)?;
        let to_m = self.get_snapshot_manifest(to_id)?;
        Ok(compute_manifest_diff(Some(&from_m), &to_m))
    }

    pub fn get_snapshot_manifest(&self, snapshot_id: &str) -> Result<SnapshotManifest, VaultError> {
        let conn = self.conn.lock().unwrap();
        let blob: Option<Vec<u8>> = conn
            .query_row(
                "SELECT manifest_blob FROM snapshots WHERE snapshot_id = ?1",
                params![snapshot_id],
                |row| row.get(0),
            )
            .optional()?;
        let blob = blob.ok_or_else(|| VaultError::SnapshotNotFound(snapshot_id.to_string()))?;
        SnapshotManifest::decode_compressed(&blob)
    }

    pub fn list_snapshots(
        &self,
        game_id: &str,
        branch: Option<&str>,
        limit: usize,
    ) -> Result<Vec<SnapshotSummary>, VaultError> {
        let conn = self.conn.lock().unwrap();
        let sql = if branch.is_some() {
            "SELECT snapshot_id, game_id, parent_id, second_parent_id, branch_name, kind,
                    device_id, note, file_count, registry_count, logical_bytes, stored_bytes,
                    pinned, created_at
             FROM snapshots
             WHERE game_id = ?1 AND branch_name = ?2
             ORDER BY created_at DESC, rowid DESC LIMIT ?3"
        } else {
            "SELECT snapshot_id, game_id, parent_id, second_parent_id, branch_name, kind,
                    device_id, note, file_count, registry_count, logical_bytes, stored_bytes,
                    pinned, created_at
             FROM snapshots
             WHERE game_id = ?1
             ORDER BY created_at DESC, rowid DESC LIMIT ?2"
        };
        let mut stmt = conn.prepare(sql)?;
        let rows = if let Some(br) = branch {
            stmt.query_map(params![game_id, br, limit as i64], row_to_snapshot_summary)?
                .collect::<Result<Vec<_>, _>>()?
        } else {
            stmt.query_map(params![game_id, limit as i64], row_to_snapshot_summary)?
                .collect::<Result<Vec<_>, _>>()?
        };
        Ok(rows)
    }


    pub(super) fn capture_workspace_into_cas(
        &self,
        game: &GameRecord,
        rule: &SaveRuleDocument,
        write_to_cas: bool,
    ) -> Result<ScannedWorkspace, VaultError> {
        let mut files = Vec::new();
        let mut registries = Vec::new();
        let mut touched_objects = Vec::new();

        for scope in &rule.scopes {
            match scope {
                ScopeRule::File(f_rule) => {
                    let resolved = self.resolver.resolve_file_template(
                        &f_rule.root,
                        &game.install_root,
                        game.steam_id_override.as_deref(),
                    )?;
                    if !resolved.canonical_root.is_dir() {
                        continue;
                    }
                    let matched_files = collect_scope_files(&resolved.canonical_root, f_rule)?;
                    for (rel_path, abs_path) in matched_files {
                        let meta = fs::metadata(&abs_path)?;
                        let size = meta.len();
                        if size > f_rule.max_file_bytes {
                            return Err(VaultError::ScopeCircuitBreaker {
                                scope_id: f_rule.id.clone(),
                                reason: format!(
                                    "文件 `{rel_path}` 大小 {size} 字节超过单文件上限 {}",
                                    f_rule.max_file_bytes
                                ),
                            });
                        }
                        let mtime_unix = meta
                            .modified()
                            .ok()
                            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                            .map(|d| d.as_secs() as i64)
                            .unwrap_or(0);

                        let (content_hash, storage) = if write_to_cas {
                            let stored = self.cas.put_file(&abs_path)?;
                            touched_objects.extend(stored.touched_objects);
                            (stored.content_hash, stored.storage)
                        } else {
                            let raw = fs::read(&abs_path)?;
                            let h = blake3::hash(&raw).to_hex().to_string();
                            (
                                h.clone(),
                                ObjectStorageRef::WholeFile { object_hash: h },
                            )
                        };

                        files.push(ManifestFileEntry {
                            scope_id: f_rule.id.clone(),
                            scope_root_template: f_rule.root.clone(),
                            rel_path,
                            size,
                            mtime_unix,
                            content_hash,
                            storage,
                        });
                    }
                }
                ScopeRule::Registry(r_rule) => {
                    let resolved = self.resolver.resolve_registry_template(&r_rule.root)?;
                    let Some(mut tree) = self.registry.capture_subtree(&resolved.subkey, r_rule)? else {
                        continue;
                    };
                    tree.canonicalize();
                    let encoded = postcard::to_stdvec(&tree)
                        .map_err(|e| VaultError::Codec(format!("encode RegistryTree: {e}")))?;
                    let tree_hash = if write_to_cas {
                        let meta = self.cas.put_bytes(CasObjectKind::RegistryTree, &encoded)?;
                        let h = meta.object_hash.clone();
                        touched_objects.push(meta);
                        h
                    } else {
                        blake3::hash(&encoded).to_hex().to_string()
                    };
                    registries.push(ManifestRegistryEntry {
                        scope_id: r_rule.id.clone(),
                        root_template: r_rule.root.clone(),
                        tree_hash,
                        key_count: tree.key_count(),
                        value_count: tree.value_count(),
                    });
                }
            }
        }

        Ok(ScannedWorkspace {
            files,
            registries,
            touched_objects,
        })
    }

}

pub(super) struct ScannedWorkspace {
    files: Vec<ManifestFileEntry>,
    registries: Vec<ManifestRegistryEntry>,
    touched_objects: Vec<StoredObjectMeta>,
}

impl ScannedWorkspace {
    /// 若当前磁盘工作区存在的每一项文件与注册表都与 `target` 中的条目内容哈希完全一致
    /// （即磁盘没有任何额外文件或未保存的新修改，仅可能缺少目录内被卸载删掉的子集），
    /// 返回仅包含这些现存项的 `SnapshotManifest`（复用 `target` 的 CAS 引用）以跳过冗余 `pre_restore` 快照。
    pub(super) fn build_subset_pre_manifest(
        &self,
        game: &GameRecord,
        device_id: &str,
        target: &SnapshotManifest,
    ) -> Option<SnapshotManifest> {
        let target_files: HashMap<(&str, &str), &ManifestFileEntry> = target
            .files
            .iter()
            .map(|f| ((f.scope_id.as_str(), f.rel_path.as_str()), f))
            .collect();
        let mut matched_files = Vec::with_capacity(self.files.len());
        for f in &self.files {
            let tf = target_files.get(&(f.scope_id.as_str(), f.rel_path.as_str()))?;
            if tf.content_hash != f.content_hash {
                return None;
            }
            matched_files.push((*tf).clone());
        }

        let target_regs: HashMap<&str, &ManifestRegistryEntry> = target
            .registries
            .iter()
            .map(|r| (r.scope_id.as_str(), r))
            .collect();
        let mut matched_regs = Vec::with_capacity(self.registries.len());
        for r in &self.registries {
            let tr = target_regs.get(r.scope_id.as_str())?;
            if tr.tree_hash != r.tree_hash {
                return None;
            }
            matched_regs.push((*tr).clone());
        }

        Some(SnapshotManifest {
            format_version: MANIFEST_FORMAT_VERSION,
            game_id: game.game_id.clone(),
            parent_id: game.head_snapshot_id.clone(),
            second_parent_id: None,
            branch_name: game.active_branch.clone(),
            kind: SnapshotKind::PreRestore,
            device_id: device_id.to_string(),
            created_at: now_unix(),
            files: matched_files,
            registries: matched_regs,
        })
    }
}

pub(super) fn collect_scope_files(
    root: &Path,
    rule: &FileScopeRule,
) -> Result<Vec<(String, PathBuf)>, VaultError> {
    let matcher = CompiledFileScopeMatcher::new(root.to_path_buf(), rule);
    let mut results = Vec::new();

    match rule.policy {
        FileScopePolicy::ExplicitFiles => {
            for rel_raw in &rule.include {
                let rel = rel_raw.trim().replace('\\', "/");
                if !matcher.matches_rel_path(&rel) {
                    continue;
                }
                let abs = root.join(rel.replace('/', std::path::MAIN_SEPARATOR_STR));
                if abs.is_file() {
                    results.push((rel, abs));
                }
            }
        }
        FileScopePolicy::IncludeGlobs | FileScopePolicy::WholeSubtree => {
            let mut walk = WalkDir::new(root).follow_links(false);
            if let Some(depth) = matcher.max_walk_depth() {
                walk = walk.max_depth(depth);
            }
            for entry in walk.into_iter().flatten() {
                if !entry.file_type().is_file() {
                    continue;
                }
                let Ok(rel_path) = entry.path().strip_prefix(root) else {
                    continue;
                };
                let rel = rel_path.to_string_lossy().replace('\\', "/");
                if !matcher.matches_rel_path(&rel) {
                    continue;
                }
                results.push((rel, entry.path().to_path_buf()));
                if results.len() > rule.max_file_count {
                    return Err(VaultError::ScopeCircuitBreaker {
                        scope_id: rule.id.clone(),
                        reason: format!("文件数量超过上限 {}", rule.max_file_count),
                    });
                }
            }
        }
    }

    results.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(results)
}

