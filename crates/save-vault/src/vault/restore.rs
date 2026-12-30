use super::tyrano_compat;
use super::{
    now_unix, CommitSnapshotRequest, GameRecord, RestoreReport, Vault,
};
use crate::error::VaultError;
use crate::manifest::{
    ManifestFileEntry, SnapshotKind, SnapshotManifest,
};
use crate::registry::RegistryTree;
use gamesaver_rule_engine::{
    compile_ci_globset, FileScopeRule, RegistryScopeRule, RuleEngineError, SaveRuleDocument,
    ScopeRule,
};
use rusqlite::{params, OptionalExtension};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use uuid::Uuid;

impl Vault {
    pub fn switch_branch(
        &self,
        game_id: &str,
        target_branch: &str,
    ) -> Result<RestoreReport, VaultError> {
        self.switch_branch_for_device(game_id, target_branch, "local")
    }

    pub fn switch_branch_for_device(
        &self,
        game_id: &str,
        target_branch: &str,
        device_id: &str,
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
        self.restore_internal(
            game_id,
            &tip_id,
            Some(target_branch),
            "switch_branch",
            device_id,
            false,
        )
    }

    pub fn restore_snapshot(
        &self,
        game_id: &str,
        snapshot_id: &str,
    ) -> Result<RestoreReport, VaultError> {
        self.restore_snapshot_for_device(game_id, snapshot_id, "local")
    }

    pub fn restore_snapshot_for_device(
        &self,
        game_id: &str,
        snapshot_id: &str,
        device_id: &str,
    ) -> Result<RestoreReport, VaultError> {
        self.restore_internal(game_id, snapshot_id, None, "restore", device_id, false)
    }

    /// 供纯净本体新装/重装后的自动存档恢复调用：若刚安装完的工作区为空，或仅残余与目标快照
    /// 内容哈希完全一致的子集（如卸载删掉 `<gameRoot>/save` 后 `AppData`/注册表仍保留未改动项），
    /// 直接跳过创建毫无意义的缺文件 `pre_restore` 快照，保持时间线干净；若检测到任何本地新改动仍严格保护。
    pub fn restore_snapshot_for_fresh_install(
        &self,
        game_id: &str,
        snapshot_id: &str,
        device_id: &str,
    ) -> Result<RestoreReport, VaultError> {
        self.restore_internal(game_id, snapshot_id, None, "restore", device_id, true)
    }

    /// 严格 7 步原子恢复与异常回滚协议
    fn restore_internal(
        &self,
        game_id: &str,
        target_snapshot_id: &str,
        switch_to_branch: Option<&str>,
        op_kind: &str,
        device_id: &str,
        skip_pre_if_subset_workspace: bool,
    ) -> Result<RestoreReport, VaultError> {
        let game = self.get_game(game_id)?;
        let rule = self.get_active_rule(game_id)?;
        let target_manifest = self.get_snapshot_manifest(target_snapshot_id)?;
        if target_manifest.game_id != game_id {
            return Err(VaultError::SnapshotNotFound(target_snapshot_id.to_string()));
        }

        // Step 2: 写前保护
        // - 若当前磁盘工作区相对 head_snapshot_id 没有任何未提交改动，直接复用 head_snapshot_id 作为回滚锚点，
        //   避免云端快进拉取或无脏档恢复在时间线顶部制造内容重复且时间更晚的冗余 pre_restore 快照；
        // - 纯净本体新装/重装且工作区为目标快照无损子集时同样跳过冗余 pre_restore；
        // - 只要工作区存在任何本地未保存改动，仍严格创建 pre_restore 保护快照兜底，绝不静默丢档。
        let advance_old_branch = switch_to_branch.is_some();
        let subset_pre_manifest = if skip_pre_if_subset_workspace {
            self.capture_workspace_into_cas(&game, &rule, false)
                .ok()
                .and_then(|s| s.build_subset_pre_manifest(&game, device_id, &target_manifest))
        } else {
            None
        };
        let (pre_restore_id, pre_manifest) = if let Some(pre_manifest) = subset_pre_manifest {
            (String::new(), pre_manifest)
        } else {
            let skip_unchanged = game.head_snapshot_id.is_some();
            let short_target = &target_snapshot_id[..target_snapshot_id.len().min(8)];
            let pre_note = if advance_old_branch {
                format!("切分支前保护快照（目标 #{short_target}）")
            } else {
                format!("恢复到 #{short_target} 前的保护快照")
            };
            let id = match self.commit_snapshot_internal(
                CommitSnapshotRequest {
                    game_id: game_id.to_string(),
                    kind: SnapshotKind::PreRestore,
                    device_id: device_id.to_string(),
                    note: Some(pre_note),
                    skip_if_unchanged: skip_unchanged,
                    pinned: false,
                },
                advance_old_branch,
            )? {
                Some(summary) => summary.snapshot_id,
                None => game
                    .head_snapshot_id
                    .clone()
                    .expect("skip_unchanged only enabled when head_snapshot_id is Some"),
            };
            let manifest = self.get_snapshot_manifest(&id)?;
            (id, manifest)
        };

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

    /// 启动崩溃恢复：对未完成的 `pending_operations` 尝试按 `pre_snapshot_id` 自动回滚工作区，
    /// 再清扫写前日志与残余 `staging/` 临时目录。
    pub fn recover_incomplete_operations(&self) -> Result<Vec<String>, VaultError> {
        let mut cleaned = Vec::new();
        let rows: Vec<(String, String, String, String, String)> = {
            let conn = self.conn.lock().unwrap();
            let mut stmt = conn.prepare(
                "SELECT op_id, game_id, pre_snapshot_id, target_snapshot, staging_dir FROM pending_operations",
            )?;
            let collected = stmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            collected
        };

        for (op_id, game_id, pre_snap_id, target_snap_id, stage_path) in rows {
            if let (Ok(game), Ok(rule), Ok(pre_manifest), Ok(target_manifest)) = (
                self.get_game(&game_id),
                self.get_active_rule(&game_id),
                self.get_snapshot_manifest(&pre_snap_id),
                self.get_snapshot_manifest(&target_snap_id),
            ) {
                let rb_stage = self.vault_root.join("staging").join(format!("{op_id}-crash-rb"));
                if fs::create_dir_all(&rb_stage).is_ok() {
                    if let (Ok(rb_files), Ok(rb_regs)) = (
                        self.stage_manifest_files(&pre_manifest, &rb_stage),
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
                    let _ = fs::remove_dir_all(&rb_stage);
                }
            }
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
            let safe_rel = validate_manifest_entry_paths(&entry.scope_id, &entry.rel_path)?;
            let stage_path = staging_dir.join(&entry.scope_id).join(&safe_rel);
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
            let safe_rel = validate_manifest_entry_paths(&entry.scope_id, &entry.rel_path)?;
            let root_tpl = resolve_entry_root_template(
                &file_rules_by_id,
                &entry.scope_id,
                &entry.scope_root_template,
            )?;
            let resolved = self.resolver.resolve_file_template(
                root_tpl,
                &game.install_root,
                game.steam_id_override.as_deref(),
            )?;
            let dest = resolved.canonical_root.join(&safe_rel);
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent)?;
            }
            let tmp = dest.with_extension(format!("gs_restore_tmp_{}", Uuid::new_v4()));
            if let Some(patched) = maybe_reconcile_tyrano_save(&dest, staged_path) {
                fs::write(&tmp, patched)?;
            } else {
                fs::copy(staged_path, &tmp)?;
            }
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
            let Ok(safe_rel) = validate_manifest_entry_paths(&prev.scope_id, &prev.rel_path) else {
                continue;
            };
            let Ok(root_tpl) = resolve_entry_root_template(
                &file_rules_by_id,
                &prev.scope_id,
                &prev.scope_root_template,
            ) else {
                continue;
            };
            if let Ok(resolved) = self.resolver.resolve_file_template(
                root_tpl,
                &game.install_root,
                game.steam_id_override.as_deref(),
            ) {
                let stale = resolved.canonical_root.join(&safe_rel);
                if stale.is_file() {
                    clear_readonly_attr(&stale);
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
            let Ok(safe_rel) = validate_manifest_entry_paths(&entry.scope_id, &entry.rel_path) else {
                continue;
            };
            let Ok(root_tpl) = resolve_entry_root_template(
                &file_rules_by_id,
                &entry.scope_id,
                &entry.scope_root_template,
            ) else {
                continue;
            };
            let Ok(resolved) = self.resolver.resolve_file_template(
                root_tpl,
                &game.install_root,
                game.steam_id_override.as_deref(),
            ) else {
                continue;
            };
            let dest = resolved.canonical_root.join(&safe_rel);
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
            let Ok(safe_rel) = validate_manifest_entry_paths(&target.scope_id, &target.rel_path) else {
                continue;
            };
            let Ok(root_tpl) = resolve_entry_root_template(
                &file_rules_by_id,
                &target.scope_id,
                &target.scope_root_template,
            ) else {
                continue;
            };
            if let Ok(resolved) = self.resolver.resolve_file_template(
                root_tpl,
                &game.install_root,
                game.steam_id_override.as_deref(),
            ) {
                let extra = resolved.canonical_root.join(&safe_rel);
                clear_readonly_attr(&extra);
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

fn validate_manifest_entry_paths(scope_id: &str, rel_path: &str) -> Result<PathBuf, VaultError> {
    let sid = scope_id.trim();
    if sid.is_empty()
        || sid == "."
        || sid == ".."
        || sid.contains("..")
        || sid
            .chars()
            .any(|c| c == '/' || c == '\\' || c == ':' || c == '\0' || c.is_control())
    {
        return Err(VaultError::RuleEngine(RuleEngineError::UnsafePath {
            path: scope_id.to_string(),
            reason: "快照清单包含非法 scope_id（存在路径穿越或控制字符）".to_string(),
        }));
    }
    if rel_path.is_empty()
        || rel_path.contains('\0')
        || rel_path.starts_with('/')
        || rel_path.starts_with('\\')
    {
        return Err(VaultError::RuleEngine(RuleEngineError::UnsafePath {
            path: rel_path.to_string(),
            reason: "快照清单包含空路径或绝对路径".to_string(),
        }));
    }
    let normalized = rel_path.replace('\\', "/");
    let mut clean = PathBuf::new();
    for comp in Path::new(&normalized).components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg.to_string_lossy();
                if s.contains(':') || s.chars().any(char::is_control) {
                    return Err(VaultError::RuleEngine(RuleEngineError::UnsafePath {
                        path: rel_path.to_string(),
                        reason: "快照清单路径包含非法盘符或控制字符".to_string(),
                    }));
                }
                clean.push(seg);
            }
            Component::ParentDir
            | Component::RootDir
            | Component::Prefix(_)
            | Component::CurDir => {
                return Err(VaultError::RuleEngine(RuleEngineError::UnsafePath {
                    path: rel_path.to_string(),
                    reason: "快照清单路径禁止包含 `..`、`.` 或绝对根目录".to_string(),
                }));
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Err(VaultError::RuleEngine(RuleEngineError::UnsafePath {
            path: rel_path.to_string(),
            reason: "快照清单相对路径不能为空".to_string(),
        }));
    }
    Ok(clean)
}

fn resolve_entry_root_template<'a>(
    file_rules_by_id: &HashMap<&str, &'a FileScopeRule>,
    scope_id: &str,
    entry_template: &'a str,
) -> Result<&'a str, VaultError> {
    if let Some(r) = file_rules_by_id.get(scope_id) {
        return Ok(r.root.as_str());
    }
    let trimmed = entry_template.trim();
    let allowed_placeholder = [
        "<gameRoot>",
        "<winAppData>",
        "<winLocalAppData>",
        "<winLocalLow>",
        "<winDocuments>",
        "<winSavedGames>",
        "<winPublicDocuments>",
        "<steamUserdata>",
        "<steamInstall>",
    ]
    .iter()
    .any(|p| trimmed.starts_with(p));
    if !allowed_placeholder || trimmed.contains("..") {
        return Err(VaultError::RuleEngine(RuleEngineError::UnsafePath {
            path: entry_template.to_string(),
            reason: format!(
                "快照作用域 `{scope_id}` 不在当前生效规则中且模板未使用受信任路径变量"
            ),
        }));
    }
    Ok(trimmed)
}

fn clear_readonly_attr(path: &Path) {
    if let Ok(meta) = fs::metadata(path) {
        let mut perms = meta.permissions();
        if perms.readonly() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                perms.set_mode(perms.mode() | 0o200);
            }
            #[cfg(not(unix))]
            {
                #[allow(clippy::permissions_set_readonly_false)]
                perms.set_readonly(false);
            }
            let _ = fs::set_permissions(path, perms);
        }
    }
}

fn maybe_reconcile_tyrano_save(dest: &Path, staged_path: &Path) -> Option<Vec<u8>> {
    if !tyrano_compat::is_tyrano_data_sav(dest) || !dest.is_file() {
        return None;
    }
    let existing = fs::read(dest).ok()?;
    let staged = fs::read(staged_path).ok()?;
    tyrano_compat::reconcile_tyrano_save_bytes(dest, &existing, &staged)
}

fn replace_file_atomic(tmp: &Path, dest: &Path) -> std::io::Result<()> {
    match fs::rename(tmp, dest) {
        Ok(()) => Ok(()),
        Err(_) => {
            // Windows 上 `fs::rename` 覆盖已存在或只读文件需先清只读属性并移除目标文件
            if dest.exists() {
                clear_readonly_attr(dest);
                fs::remove_file(dest)?;
            }
            fs::rename(tmp, dest)
        }
    }
}

