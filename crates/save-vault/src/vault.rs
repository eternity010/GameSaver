use crate::cas::{CasObjectKind, CasStore, ChunkList, StoredObjectMeta};
use crate::error::VaultError;
use crate::manifest::{
    compute_manifest_diff, ManifestFileEntry, ManifestRegistryEntry, ObjectStorageRef,
    SnapshotDiff, SnapshotKind, SnapshotManifest, MANIFEST_FORMAT_VERSION,
};
use crate::registry::{default_registry_backend, RegistryBackend, RegistryTree};
use crate::schema::configure_and_migrate;
use gamesaver_rule_engine::{
    FileScopePolicy, FileScopeRule, PathResolver, PlatformSource, RegistryScopeRule, RuleSource,
    SaveRuleDocument, ScopeRule,
};
use globset::{Glob, GlobSet, GlobSetBuilder};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;
use walkdir::WalkDir;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegisterGameRequest {
    pub game_id: String,
    pub display_name: String,
    pub install_root: PathBuf,
    pub executable_rel: PathBuf,
    pub platform_source: PlatformSource,
    pub platform_app_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GameRecord {
    pub game_id: String,
    pub display_name: String,
    pub install_root: PathBuf,
    pub executable_rel: PathBuf,
    pub platform_source: String,
    pub platform_app_id: Option<String>,
    pub steam_id_override: Option<String>,
    pub active_branch: String,
    pub head_snapshot_id: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone)]
pub struct CommitSnapshotRequest {
    pub game_id: String,
    pub kind: SnapshotKind,
    pub device_id: String,
    pub note: Option<String>,
    pub skip_if_unchanged: bool,
    pub pinned: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotSummary {
    pub snapshot_id: String,
    pub game_id: String,
    pub parent_id: Option<String>,
    pub second_parent_id: Option<String>,
    pub branch_name: String,
    pub kind: SnapshotKind,
    pub device_id: String,
    pub note: Option<String>,
    pub file_count: u32,
    pub registry_count: u32,
    pub logical_bytes: u64,
    pub stored_bytes: u64,
    pub pinned: bool,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BranchInfo {
    pub game_id: String,
    pub branch_name: String,
    pub tip_snapshot_id: String,
    pub is_conflict: bool,
    pub is_active: bool,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceDiff {
    pub game_id: String,
    pub head_snapshot_id: Option<String>,
    pub has_changes: bool,
    pub diff: SnapshotDiff,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RestoreReport {
    pub game_id: String,
    pub pre_restore_snapshot_id: String,
    pub restored_snapshot_id: String,
    pub active_branch: String,
    pub files_written: usize,
    pub files_removed: usize,
    pub registries_restored: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RetentionPolicy {
    pub keep_versions_per_branch: usize,
    pub keep_autosaves_per_game: usize,
}

impl Default for RetentionPolicy {
    fn default() -> Self {
        Self {
            keep_versions_per_branch: 20,
            keep_autosaves_per_game: 2,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GcReport {
    pub pruned_snapshots: usize,
    pub removed_cas_objects: usize,
    pub reclaimed_bytes: u64,
}

#[derive(Debug, Clone)]
pub struct ConflictMergeRequest {
    pub game_id: String,
    pub branch_name: String,
    pub parent_id: String,
    pub second_parent_id: String,
    pub content_source_snapshot_id: String,
    pub device_id: String,
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncRemoteRecord {
    pub remote_id: String,
    pub name: String,
    pub driver: String,
    pub config_encrypted: Vec<u8>,
    pub e2e_enabled: bool,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncRefRecord {
    pub remote_id: String,
    pub remote_name: String,
    pub remote_driver: String,
    pub game_id: String,
    pub branch_name: String,
    pub remote_tip_id: Option<String>,
    pub last_synced_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuleSuggestionRecord {
    pub suggestion_id: String,
    pub game_id: String,
    pub session_id: String,
    pub proposed_yaml: String,
    pub summary_json: String,
    pub status: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScrubReport {
    pub checked_snapshots: usize,
    pub checked_objects: usize,
    pub corrupted_objects: Vec<String>,
    pub missing_objects: Vec<String>,
}

impl ScrubReport {
    pub fn is_healthy(&self) -> bool {
        self.corrupted_objects.is_empty() && self.missing_objects.is_empty()
    }
}

pub struct Vault {
    conn: Mutex<Connection>,
    vault_root: PathBuf,
    cas: CasStore,
    resolver: Arc<dyn PathResolver>,
    registry: Box<dyn RegistryBackend>,
}

impl Vault {
    pub fn open(vault_root: PathBuf, resolver: Arc<dyn PathResolver>) -> Result<Self, VaultError> {
        Self::open_with_registry(vault_root, resolver, default_registry_backend())
    }

    pub fn open_with_registry(
        vault_root: PathBuf,
        resolver: Arc<dyn PathResolver>,
        registry: Box<dyn RegistryBackend>,
    ) -> Result<Self, VaultError> {
        fs::create_dir_all(&vault_root)?;
        fs::create_dir_all(vault_root.join("staging"))?;
        let cas = CasStore::new(vault_root.join("objects"))?;
        let db_path = vault_root.join("vault.db");
        let mut conn = Connection::open(db_path)?;
        configure_and_migrate(&mut conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
            vault_root,
            cas,
            resolver,
            registry,
        })
    }

    pub fn vault_root(&self) -> &Path {
        &self.vault_root
    }

    pub fn cas(&self) -> &CasStore {
        &self.cas
    }

    pub fn register_game(&self, req: RegisterGameRequest) -> Result<GameRecord, VaultError> {
        let now = now_unix();
        let platform_str = serde_json::to_value(req.platform_source)
            .ok()
            .and_then(|v| v.as_str().map(ToString::to_string))
            .unwrap_or_else(|| "local".to_string());
        let install_str = req.install_root.to_string_lossy().into_owned();
        let exe_str = req.executable_rel.to_string_lossy().replace('\\', "/");

        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO games (
                game_id, display_name, install_root, executable_rel, platform_source,
                platform_app_id, active_branch, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'main', ?7, ?7)
             ON CONFLICT(game_id) DO UPDATE SET
                display_name = excluded.display_name,
                install_root = excluded.install_root,
                executable_rel = excluded.executable_rel,
                platform_source = excluded.platform_source,
                platform_app_id = excluded.platform_app_id,
                updated_at = excluded.updated_at",
            params![
                req.game_id,
                req.display_name,
                install_str,
                exe_str,
                platform_str,
                req.platform_app_id,
                now
            ],
        )?;
        drop(conn);
        self.get_game(&req.game_id)
    }

    pub fn get_game(&self, game_id: &str) -> Result<GameRecord, VaultError> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT game_id, display_name, install_root, executable_rel, platform_source,
                    platform_app_id, steam_id_override, active_branch, head_snapshot_id,
                    created_at, updated_at
             FROM games WHERE game_id = ?1",
            params![game_id],
            row_to_game,
        )
        .optional()?
        .ok_or_else(|| VaultError::GameNotFound(game_id.to_string()))
    }

    pub fn list_games(&self) -> Result<Vec<GameRecord>, VaultError> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT game_id, display_name, install_root, executable_rel, platform_source,
                    platform_app_id, steam_id_override, active_branch, head_snapshot_id,
                    created_at, updated_at
             FROM games ORDER BY display_name ASC",
        )?;
        let rows = stmt
            .query_map([], row_to_game)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn update_game_install_root(&self, game_id: &str, new_root: &Path) -> Result<(), VaultError> {
        let now = now_unix();
        let conn = self.conn.lock().unwrap();
        let affected = conn.execute(
            "UPDATE games SET install_root = ?1, updated_at = ?2 WHERE game_id = ?3",
            params![new_root.to_string_lossy().as_ref(), now, game_id],
        )?;
        if affected == 0 {
            return Err(VaultError::GameNotFound(game_id.to_string()));
        }
        Ok(())
    }

    pub fn set_steam_id_override(
        &self,
        game_id: &str,
        steam_id: Option<&str>,
    ) -> Result<(), VaultError> {
        let now = now_unix();
        let conn = self.conn.lock().unwrap();
        let affected = conn.execute(
            "UPDATE games SET steam_id_override = ?1, updated_at = ?2 WHERE game_id = ?3",
            params![steam_id, now, game_id],
        )?;
        if affected == 0 {
            return Err(VaultError::GameNotFound(game_id.to_string()));
        }
        Ok(())
    }

    pub fn set_active_rule(
        &self,
        game_id: &str,
        rule: SaveRuleDocument,
    ) -> Result<String, VaultError> {
        let _ = self.get_game(game_id)?;
        let yaml = serde_yaml::to_string(&rule)?;
        let rule_id = Uuid::new_v4().to_string();
        let now = now_unix();
        let source_str = rule_source_str(rule.source);

        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        tx.execute(
            "UPDATE save_rules SET status = 'archived', updated_at = ?1 WHERE game_id = ?2 AND status = 'active'",
            params![now, game_id],
        )?;
        tx.execute(
            "INSERT INTO save_rules (rule_id, game_id, status, source, confidence, rule_yaml, created_at, updated_at)
             VALUES (?1, ?2, 'active', ?3, ?4, ?5, ?6, ?6)",
            params![rule_id, game_id, source_str, rule.confidence as i64, yaml, now],
        )?;
        tx.commit()?;
        Ok(rule_id)
    }

    pub fn get_active_rule(&self, game_id: &str) -> Result<SaveRuleDocument, VaultError> {
        let conn = self.conn.lock().unwrap();
        let yaml: Option<String> = conn
            .query_row(
                "SELECT rule_yaml FROM save_rules WHERE game_id = ?1 AND status = 'active' ORDER BY updated_at DESC LIMIT 1",
                params![game_id],
                |row| row.get(0),
            )
            .optional()?;
        let yaml = yaml.ok_or_else(|| VaultError::ActiveRuleNotFound(game_id.to_string()))?;
        Ok(serde_yaml::from_str(&yaml)?)
    }

    pub fn insert_rule_suggestion(
        &self,
        game_id: &str,
        session_id: &str,
        proposed_rule: &SaveRuleDocument,
        summary_json: &str,
    ) -> Result<String, VaultError> {
        let _ = self.get_game(game_id)?;
        let suggestion_id = Uuid::new_v4().to_string();
        let yaml = serde_yaml::to_string(proposed_rule)?;
        let now = now_unix();
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO rule_suggestions (suggestion_id, game_id, session_id, proposed_yaml, summary_json, status, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, 'pending', ?6)",
            params![suggestion_id, game_id, session_id, yaml, summary_json, now],
        )?;
        Ok(suggestion_id)
    }

    pub fn list_rule_suggestions(
        &self,
        game_id: Option<&str>,
        pending_only: bool,
    ) -> Result<Vec<RuleSuggestionRecord>, VaultError> {
        let conn = self.conn.lock().unwrap();
        let mut rows_out = Vec::new();
        let sql = match (game_id.is_some(), pending_only) {
            (true, true) => {
                "SELECT suggestion_id, game_id, session_id, proposed_yaml, summary_json, status, created_at
                 FROM rule_suggestions WHERE game_id = ?1 AND status = 'pending' ORDER BY created_at DESC"
            }
            (true, false) => {
                "SELECT suggestion_id, game_id, session_id, proposed_yaml, summary_json, status, created_at
                 FROM rule_suggestions WHERE game_id = ?1 ORDER BY created_at DESC"
            }
            (false, true) => {
                "SELECT suggestion_id, game_id, session_id, proposed_yaml, summary_json, status, created_at
                 FROM rule_suggestions WHERE status = 'pending' ORDER BY created_at DESC"
            }
            (false, false) => {
                "SELECT suggestion_id, game_id, session_id, proposed_yaml, summary_json, status, created_at
                 FROM rule_suggestions ORDER BY created_at DESC"
            }
        };
        let mut stmt = conn.prepare(sql)?;
        let mapper = |r: &rusqlite::Row<'_>| -> rusqlite::Result<RuleSuggestionRecord> {
            Ok(RuleSuggestionRecord {
                suggestion_id: r.get(0)?,
                game_id: r.get(1)?,
                session_id: r.get(2)?,
                proposed_yaml: r.get(3)?,
                summary_json: r.get(4)?,
                status: r.get(5)?,
                created_at: r.get(6)?,
            })
        };
        if let Some(gid) = game_id {
            for r in stmt.query_map(params![gid], mapper)? {
                rows_out.push(r?);
            }
        } else {
            for r in stmt.query_map([], mapper)? {
                rows_out.push(r?);
            }
        }
        Ok(rows_out)
    }

    pub fn accept_rule_suggestion(&self, suggestion_id: &str) -> Result<String, VaultError> {
        let (game_id, yaml): (String, String) = {
            let conn = self.conn.lock().unwrap();
            conn.query_row(
                "SELECT game_id, proposed_yaml FROM rule_suggestions WHERE suggestion_id = ?1",
                params![suggestion_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
            .ok_or_else(|| VaultError::SnapshotNotFound(format!("rule_suggestion:{suggestion_id}")))?
        };
        let doc: SaveRuleDocument = serde_yaml::from_str(&yaml)?;
        let rule_id = self.set_active_rule(&game_id, doc)?;
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE rule_suggestions SET status = 'accepted' WHERE suggestion_id = ?1",
            params![suggestion_id],
        )?;
        Ok(rule_id)
    }

    pub fn dismiss_rule_suggestion(&self, suggestion_id: &str) -> Result<(), VaultError> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE rule_suggestions SET status = 'dismissed' WHERE suggestion_id = ?1",
            params![suggestion_id],
        )?;
        Ok(())
    }

    // --- Phase 3 同步引擎支撑原语（DAG 血缘查询、远端快照导入、双亲合并提交、分支管理）---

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

    /// 收集近期若干祖先快照 ID（供填充远端 `.ref` 加速首轮 DAG 判定）
    pub fn recent_ancestors(
        &self,
        snapshot_id: &str,
        max_count: usize,
    ) -> Result<Vec<String>, VaultError> {
        let conn = self.conn.lock().unwrap();
        let mut out = Vec::new();
        let mut curr = Some(snapshot_id.to_string());
        while let Some(id) = curr {
            if out.len() >= max_count {
                break;
            }
            let parent: Option<Option<String>> = conn
                .query_row(
                    "SELECT parent_id FROM snapshots WHERE snapshot_id = ?1",
                    params![id],
                    |r| r.get(0),
                )
                .optional()?;
            match parent.flatten() {
                Some(p) => {
                    out.push(p.clone());
                    curr = Some(p);
                }
                None => break,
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

    pub fn commit_snapshot(
        &self,
        req: CommitSnapshotRequest,
    ) -> Result<Option<SnapshotSummary>, VaultError> {
        self.commit_snapshot_internal(req, true)
    }

    fn commit_snapshot_internal(
        &self,
        req: CommitSnapshotRequest,
        advance_branch_tip: bool,
    ) -> Result<Option<SnapshotSummary>, VaultError> {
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

    pub fn switch_branch(
        &self,
        game_id: &str,
        target_branch: &str,
    ) -> Result<RestoreReport, VaultError> {
        let tip_id: String = {
            let conn = self.conn.lock().unwrap();
            conn.query_row(
                "SELECT tip_snapshot_id FROM branches WHERE game_id = ?1 AND branch_name = ?2",
                params![game_id, target_branch],
                |row| row.get(0),
            )
            .optional()?
            .ok_or_else(|| VaultError::BranchNotFound {
                game_id: game_id.to_string(),
                branch: target_branch.to_string(),
            })?
        };
        self.restore_internal(game_id, &tip_id, Some(target_branch), "switch_branch")
    }

    pub fn restore_snapshot(
        &self,
        game_id: &str,
        snapshot_id: &str,
    ) -> Result<RestoreReport, VaultError> {
        self.restore_internal(game_id, snapshot_id, None, "restore")
    }

    /// 严格 7 步原子恢复与异常回滚协议
    fn restore_internal(
        &self,
        game_id: &str,
        target_snapshot_id: &str,
        switch_to_branch: Option<&str>,
        op_kind: &str,
    ) -> Result<RestoreReport, VaultError> {
        let game = self.get_game(game_id)?;
        let rule = self.get_active_rule(game_id)?;
        let target_manifest = self.get_snapshot_manifest(target_snapshot_id)?;
        if target_manifest.game_id != game_id {
            return Err(VaultError::SnapshotNotFound(target_snapshot_id.to_string()));
        }

        // Step 2: 强制写前保护（切换分支时将 pre_restore 保存为原分支最新 tip，防止切回来丢失进度）
        let advance_old_branch = switch_to_branch.is_some();
        let pre_summary = self
            .commit_snapshot_internal(
                CommitSnapshotRequest {
                    game_id: game_id.to_string(),
                    kind: SnapshotKind::PreRestore,
                    device_id: "local".to_string(),
                    note: Some(format!("pre_{op_kind} before {target_snapshot_id}")),
                    skip_if_unchanged: false,
                    pinned: false,
                },
                advance_old_branch,
            )?
            .expect("skip_if_unchanged=false always yields summary");
        let pre_restore_id = pre_summary.snapshot_id.clone();
        let pre_manifest = self.get_snapshot_manifest(&pre_restore_id)?;

        // Step 3: 预解压并全量 BLAKE3 校验到 staging/<op_id>/（此步失败零污染工作区）
        let op_id = Uuid::new_v4().to_string();
        let staging_dir = self.vault_root.join("staging").join(&op_id);
        fs::create_dir_all(&staging_dir)?;

        let staged_files = match self.stage_manifest_files(&target_manifest, &staging_dir) {
            Ok(list) => list,
            Err(err) => {
                let _ = fs::remove_dir_all(&staging_dir);
                return Err(err);
            }
        };
        let decoded_registries = match self.decode_manifest_registries(&target_manifest) {
            Ok(map) => map,
            Err(err) => {
                let _ = fs::remove_dir_all(&staging_dir);
                return Err(err);
            }
        };

        // Step 4: 登记 pending_operations 写前日志
        {
            let conn = self.conn.lock().unwrap();
            conn.execute(
                "INSERT INTO pending_operations (op_id, game_id, op_kind, pre_snapshot_id, target_snapshot, staging_dir, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    op_id,
                    game_id,
                    op_kind,
                    pre_restore_id,
                    target_snapshot_id,
                    staging_dir.to_string_lossy().as_ref(),
                    now_unix()
                ],
            )?;
        }

        // Step 5 & 6: 切换磁盘文件与注册表；任何错误触发从 pre_restore 回滚
        let apply_result = self.apply_staged_workspace(
            &game,
            &rule,
            &pre_manifest,
            &target_manifest,
            &staged_files,
            &decoded_registries,
        );

        let (files_written, files_removed, registries_restored) = match apply_result {
            Ok(counts) => counts,
            Err(apply_err) => {
                // 逐项 best-effort 自动回滚至 pre_restore 状态（跳过内容未变文件，不因单个锁文件中断其余文件回滚）
                let rollback_stage = self.vault_root.join("staging").join(format!("{op_id}-rb"));
                if let (Ok(rb_files), Ok(rb_regs)) = (
                    self.stage_manifest_files(&pre_manifest, &rollback_stage),
                    self.decode_manifest_registries(&pre_manifest),
                ) {
                    self.rollback_workspace_best_effort(
                        &game,
                        &rule,
                        &target_manifest,
                        &rb_files,
                        &rb_regs,
                    );
                }
                let _ = fs::remove_dir_all(&rollback_stage);
                let _ = fs::remove_dir_all(&staging_dir);
                let conn = self.conn.lock().unwrap();
                let _ = conn.execute(
                    "DELETE FROM pending_operations WHERE op_id = ?1",
                    params![op_id],
                );
                return Err(VaultError::RestoreFailed {
                    pre_restore_id,
                    reason: apply_err.to_string(),
                });
            }
        };

        // Step 7: 提交元数据并清理暂存区
        let new_branch = switch_to_branch
            .map(ToString::to_string)
            .unwrap_or(game.active_branch);
        {
            let mut conn = self.conn.lock().unwrap();
            let tx = conn.transaction()?;
            tx.execute(
                "UPDATE games SET active_branch = ?1, head_snapshot_id = ?2, updated_at = ?3 WHERE game_id = ?4",
                params![new_branch, target_snapshot_id, now_unix(), game_id],
            )?;
            tx.execute(
                "DELETE FROM pending_operations WHERE op_id = ?1",
                params![op_id],
            )?;
            tx.commit()?;
        }
        let _ = fs::remove_dir_all(&staging_dir);

        Ok(RestoreReport {
            game_id: game_id.to_string(),
            pre_restore_snapshot_id: pre_restore_id,
            restored_snapshot_id: target_snapshot_id.to_string(),
            active_branch: new_branch,
            files_written,
            files_removed,
            registries_restored,
        })
    }

    /// 剪枝并回收孤儿 CAS 对象：强约束“先完成 SQLite 事务 COMMIT，再物理删除零引用对象”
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

    /// 启动崩溃恢复：清扫未完成的 `pending_operations` 与残余 `staging/` 临时目录
    pub fn recover_incomplete_operations(&self) -> Result<Vec<String>, VaultError> {
        let mut cleaned = Vec::new();
        let rows: Vec<(String, String)> = {
            let conn = self.conn.lock().unwrap();
            let mut stmt = conn.prepare("SELECT op_id, staging_dir FROM pending_operations")?;
            let collected = stmt
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
                .collect::<Result<Vec<_>, _>>()?;
            collected
        };

        for (op_id, stage_path) in rows {
            let _ = fs::remove_dir_all(&stage_path);
            let conn = self.conn.lock().unwrap();
            conn.execute("DELETE FROM pending_operations WHERE op_id = ?1", params![op_id])?;
            cleaned.push(op_id);
        }

        // 清扫未登记的孤儿 staging 子目录
        let staging_root = self.vault_root.join("staging");
        if staging_root.is_dir() {
            for entry in fs::read_dir(&staging_root)?.flatten() {
                if entry.path().is_dir() {
                    let _ = fs::remove_dir_all(entry.path());
                }
            }
        }
        Ok(cleaned)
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

    fn capture_workspace_into_cas(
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

    fn stage_manifest_files(
        &self,
        manifest: &SnapshotManifest,
        staging_dir: &Path,
    ) -> Result<Vec<(ManifestFileEntry, PathBuf)>, VaultError> {
        let mut staged = Vec::with_capacity(manifest.files.len());
        for entry in &manifest.files {
            let stage_path = staging_dir
                .join(&entry.scope_id)
                .join(entry.rel_path.replace('/', std::path::MAIN_SEPARATOR_STR));
            self.cas
                .extract_file_verified(&entry.storage, &entry.content_hash, &stage_path)?;
            staged.push((entry.clone(), stage_path));
        }
        Ok(staged)
    }

    fn decode_manifest_registries(
        &self,
        manifest: &SnapshotManifest,
    ) -> Result<BTreeMap<String, RegistryTree>, VaultError> {
        let mut map = BTreeMap::new();
        for reg in &manifest.registries {
            let raw = self.cas.read_verified_bytes(&reg.tree_hash)?;
            let tree: RegistryTree = postcard::from_bytes(&raw).map_err(|e| {
                VaultError::CorruptedCasObject {
                    hash: reg.tree_hash.clone(),
                    reason: format!("解析 RegistryTree 失败：{e}"),
                }
            })?;
            map.insert(reg.scope_id.clone(), tree);
        }
        Ok(map)
    }

    fn apply_staged_workspace(
        &self,
        game: &GameRecord,
        rule: &SaveRuleDocument,
        previous_manifest: &SnapshotManifest,
        target_manifest: &SnapshotManifest,
        staged_files: &[(ManifestFileEntry, PathBuf)],
        decoded_registries: &BTreeMap<String, RegistryTree>,
    ) -> Result<(usize, usize, usize), VaultError> {
        let file_rules_by_id: HashMap<&str, &FileScopeRule> = rule
            .scopes
            .iter()
            .filter_map(|s| match s {
                ScopeRule::File(f) => Some((f.id.as_str(), f)),
                _ => None,
            })
            .collect();
        let reg_rules_by_id: HashMap<&str, &RegistryScopeRule> = rule
            .scopes
            .iter()
            .filter_map(|s| match s {
                ScopeRule::Registry(r) => Some((r.id.as_str(), r)),
                _ => None,
            })
            .collect();

        // 1. 写入目标快照中的全部文件（同盘符临时文件落盘 + 原子替换）
        let mut files_written = 0usize;
        let mut target_keys: HashSet<(String, String)> = HashSet::new();

        for (entry, staged_path) in staged_files {
            let root_tpl = file_rules_by_id
                .get(entry.scope_id.as_str())
                .map(|r| r.root.as_str())
                .unwrap_or(entry.scope_root_template.as_str());
            let resolved = self.resolver.resolve_file_template(
                root_tpl,
                &game.install_root,
                game.steam_id_override.as_deref(),
            )?;
            let dest = resolved
                .canonical_root
                .join(entry.rel_path.replace('/', std::path::MAIN_SEPARATOR_STR));
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent)?;
            }
            let tmp = dest.with_extension(format!("gs_restore_tmp_{}", Uuid::new_v4()));
            fs::copy(staged_path, &tmp)?;
            if let Err(err) = replace_file_atomic(&tmp, &dest) {
                let _ = fs::remove_file(&tmp);
                return Err(VaultError::Io(err));
            }
            files_written += 1;
            target_keys.insert((entry.scope_id.clone(), entry.rel_path.to_ascii_lowercase()));
        }

        // 2. 删除 previous_manifest 中存在但目标快照中不存在的受保护旧文件（不触碰 exclude 文件）
        let mut files_removed = 0usize;
        for prev in &previous_manifest.files {
            let key = (prev.scope_id.clone(), prev.rel_path.to_ascii_lowercase());
            if target_keys.contains(&key) {
                continue;
            }
            if let Some(f_rule) = file_rules_by_id.get(prev.scope_id.as_str()) {
                if let Some(ex) = compile_ci_globset(&f_rule.exclude) {
                    if ex.is_match(prev.rel_path.to_ascii_lowercase()) {
                        continue;
                    }
                }
            }
            let root_tpl = file_rules_by_id
                .get(prev.scope_id.as_str())
                .map(|r| r.root.as_str())
                .unwrap_or(prev.scope_root_template.as_str());
            if let Ok(resolved) = self.resolver.resolve_file_template(
                root_tpl,
                &game.install_root,
                game.steam_id_override.as_deref(),
            ) {
                let stale = resolved
                    .canonical_root
                    .join(prev.rel_path.replace('/', std::path::MAIN_SEPARATOR_STR));
                if stale.is_file() {
                    fs::remove_file(&stale)?;
                    files_removed += 1;
                }
            }
        }

        // 3. 差分恢复所有注册表作用域（保留 exclude_values）
        let mut registries_restored = 0usize;
        for (scope_id, r_rule) in &reg_rules_by_id {
            let resolved = self.resolver.resolve_registry_template(&r_rule.root)?;
            let target_tree = decoded_registries.get(*scope_id);
            let had_prev = previous_manifest
                .registries
                .iter()
                .any(|r| r.scope_id == *scope_id);
            let has_target = target_manifest
                .registries
                .iter()
                .any(|r| r.scope_id == *scope_id);
            if had_prev || has_target {
                self.registry
                    .restore_subtree(&resolved.subkey, target_tree, r_rule)?;
                registries_restored += 1;
            }
        }

        Ok((files_written, files_removed, registries_restored))
    }

    fn rollback_workspace_best_effort(
        &self,
        game: &GameRecord,
        rule: &SaveRuleDocument,
        attempted_target: &SnapshotManifest,
        pre_staged_files: &[(ManifestFileEntry, PathBuf)],
        pre_registries: &BTreeMap<String, RegistryTree>,
    ) {
        let file_rules_by_id: HashMap<&str, &FileScopeRule> = rule
            .scopes
            .iter()
            .filter_map(|s| match s {
                ScopeRule::File(f) => Some((f.id.as_str(), f)),
                _ => None,
            })
            .collect();
        let reg_rules_by_id: HashMap<&str, &RegistryScopeRule> = rule
            .scopes
            .iter()
            .filter_map(|s| match s {
                ScopeRule::Registry(r) => Some((r.id.as_str(), r)),
                _ => None,
            })
            .collect();

        let mut pre_keys: HashSet<(String, String)> = HashSet::new();
        for (entry, staged_path) in pre_staged_files {
            pre_keys.insert((entry.scope_id.clone(), entry.rel_path.to_ascii_lowercase()));
            let root_tpl = file_rules_by_id
                .get(entry.scope_id.as_str())
                .map(|r| r.root.as_str())
                .unwrap_or(entry.scope_root_template.as_str());
            let Ok(resolved) = self.resolver.resolve_file_template(
                root_tpl,
                &game.install_root,
                game.steam_id_override.as_deref(),
            ) else {
                continue;
            };
            let dest = resolved
                .canonical_root
                .join(entry.rel_path.replace('/', std::path::MAIN_SEPARATOR_STR));
            // 若当前磁盘内容已经等于 pre_restore，则跳过改写（避免碰仍被锁定的未改文件）
            if let Ok(existing) = fs::read(&dest) {
                if blake3::hash(&existing).to_hex().as_str() == entry.content_hash.as_str() {
                    continue;
                }
            }
            if let Some(parent) = dest.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let tmp = dest.with_extension(format!("gs_rb_tmp_{}", Uuid::new_v4()));
            if fs::copy(staged_path, &tmp).is_ok() && replace_file_atomic(&tmp, &dest).is_err() {
                let _ = fs::remove_file(&tmp);
            }
        }

        // 移除恢复中途新写入但 pre_restore 中原本不存在的文件
        for target in &attempted_target.files {
            let key = (target.scope_id.clone(), target.rel_path.to_ascii_lowercase());
            if pre_keys.contains(&key) {
                continue;
            }
            let root_tpl = file_rules_by_id
                .get(target.scope_id.as_str())
                .map(|r| r.root.as_str())
                .unwrap_or(target.scope_root_template.as_str());
            if let Ok(resolved) = self.resolver.resolve_file_template(
                root_tpl,
                &game.install_root,
                game.steam_id_override.as_deref(),
            ) {
                let extra = resolved
                    .canonical_root
                    .join(target.rel_path.replace('/', std::path::MAIN_SEPARATOR_STR));
                let _ = fs::remove_file(&extra);
            }
        }

        for (scope_id, r_rule) in reg_rules_by_id {
            if let Ok(resolved) = self.resolver.resolve_registry_template(&r_rule.root) {
                let _ = self
                    .registry
                    .restore_subtree(&resolved.subkey, pre_registries.get(scope_id), r_rule);
            }
        }
    }
}

struct ScannedWorkspace {
    files: Vec<ManifestFileEntry>,
    registries: Vec<ManifestRegistryEntry>,
    touched_objects: Vec<StoredObjectMeta>,
}

fn collect_scope_files(
    root: &Path,
    rule: &FileScopeRule,
) -> Result<Vec<(String, PathBuf)>, VaultError> {
    let exclude_set = compile_ci_globset(&rule.exclude);
    let mut results = Vec::new();

    match rule.policy {
        FileScopePolicy::ExplicitFiles => {
            for rel_raw in &rule.include {
                let rel = rel_raw.trim().replace('\\', "/");
                if rel.is_empty() || rel.contains("..") {
                    continue;
                }
                if exclude_set
                    .as_ref()
                    .map(|g| g.is_match(rel.to_ascii_lowercase()))
                    .unwrap_or(false)
                {
                    continue;
                }
                let abs = root.join(rel.replace('/', std::path::MAIN_SEPARATOR_STR));
                if abs.is_file() {
                    results.push((rel, abs));
                }
            }
        }
        FileScopePolicy::IncludeGlobs | FileScopePolicy::WholeSubtree => {
            let include_set = if rule.policy == FileScopePolicy::IncludeGlobs {
                compile_ci_globset(&rule.include)
            } else {
                None
            };
            for entry in WalkDir::new(root)
                .follow_links(false)
                .into_iter()
                .flatten()
            {
                if !entry.file_type().is_file() {
                    continue;
                }
                let Ok(rel_path) = entry.path().strip_prefix(root) else {
                    continue;
                };
                let rel = rel_path.to_string_lossy().replace('\\', "/");
                let rel_lower = rel.to_ascii_lowercase();
                if exclude_set
                    .as_ref()
                    .map(|g| g.is_match(&rel_lower))
                    .unwrap_or(false)
                {
                    continue;
                }
                if let Some(inc) = &include_set {
                    if !inc.is_match(&rel_lower) {
                        continue;
                    }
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

fn compile_ci_globset(patterns: &[String]) -> Option<GlobSet> {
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

fn replace_file_atomic(tmp: &Path, dest: &Path) -> std::io::Result<()> {
    match fs::rename(tmp, dest) {
        Ok(()) => Ok(()),
        Err(_) => {
            // Windows 上 `fs::rename` 覆盖已存在文件有时需先删后重命名或覆盖写
            if dest.exists() {
                fs::remove_file(dest)?;
            }
            fs::rename(tmp, dest)
        }
    }
}

fn validate_branch_name(name: &str) -> Result<(), VaultError> {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed.len() > 64
        || trimmed.contains("..")
        || trimmed.starts_with('/')
        || trimmed.ends_with('/')
        || trimmed
            .chars()
            .any(|c| c.is_control() || matches!(c, '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
    {
        return Err(VaultError::InvalidBranchName(name.to_string()));
    }
    Ok(())
}

fn row_to_game(row: &rusqlite::Row<'_>) -> rusqlite::Result<GameRecord> {
    Ok(GameRecord {
        game_id: row.get(0)?,
        display_name: row.get(1)?,
        install_root: PathBuf::from(row.get::<_, String>(2)?),
        executable_rel: PathBuf::from(row.get::<_, String>(3)?),
        platform_source: row.get(4)?,
        platform_app_id: row.get(5)?,
        steam_id_override: row.get(6)?,
        active_branch: row.get(7)?,
        head_snapshot_id: row.get(8)?,
        created_at: row.get(9)?,
        updated_at: row.get(10)?,
    })
}

fn row_to_snapshot_summary(row: &rusqlite::Row<'_>) -> rusqlite::Result<SnapshotSummary> {
    let kind_str: String = row.get(5)?;
    Ok(SnapshotSummary {
        snapshot_id: row.get(0)?,
        game_id: row.get(1)?,
        parent_id: row.get(2)?,
        second_parent_id: row.get(3)?,
        branch_name: row.get(4)?,
        kind: SnapshotKind::from_db_str(&kind_str),
        device_id: row.get(6)?,
        note: row.get(7)?,
        file_count: row.get::<_, i64>(8)? as u32,
        registry_count: row.get::<_, i64>(9)? as u32,
        logical_bytes: row.get::<_, i64>(10)? as u64,
        stored_bytes: row.get::<_, i64>(11)? as u64,
        pinned: row.get::<_, i64>(12)? != 0,
        created_at: row.get(13)?,
    })
}

fn rule_source_str(source: RuleSource) -> &'static str {
    match source {
        RuleSource::Manifest => "manifest",
        RuleSource::EnginePlugin => "engine_plugin",
        RuleSource::EtwLearned => "etw_learned",
        RuleSource::UserManual => "user_manual",
    }
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}
