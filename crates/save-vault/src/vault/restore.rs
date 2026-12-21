use super::snapshot::compile_ci_globset;
use super::{
    now_unix, CommitSnapshotRequest, GameRecord, RestoreReport, Vault,
};
use crate::error::VaultError;
use crate::manifest::{ManifestFileEntry, SnapshotKind, SnapshotManifest};
use crate::registry::RegistryTree;
use gamesaver_rule_engine::{FileScopeRule, RegistryScopeRule, SaveRuleDocument, ScopeRule};
use rusqlite::{params, OptionalExtension};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use uuid::Uuid;

impl Vault {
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

