use crate::crypto::{AeadCodec, KdfParams, PayloadCodec, PlainCodec, RecoveryKey, RepoMetadata};
use crate::error::SyncError;
use crate::pack::{
    build_packs, decode_pack_index, encode_pack_index, verify_and_unpack_all, PackIndex,
    PackIndexEntry, PackInputEntry,
};
use crate::storage::RemoteStorage;
use bytes::Bytes;
use gamesaver_rule_engine::{PlatformSource, SaveRuleDocument};
use gamesaver_save_vault::{
    CasObjectKind, ConflictMergeRequest, RegisterGameRequest, RestoreReport, SnapshotDiff,
    SnapshotManifest, Vault,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

const REPO_PREFIX: &str = "gamesaver-v2";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteBranchRef {
    pub format_version: u32,
    pub game_id: String,
    pub branch_name: String,
    pub device_id: String,
    pub device_name: String,
    pub tip_snapshot_id: String,
    pub recent_ancestors: Vec<String>,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteCatalogGameEntry {
    pub game_id: String,
    pub display_name: String,
    pub executable_rel: String,
    pub platform_source: String,
    pub platform_app_id: Option<String>,
    pub active_branch: String,
    pub rule_yaml: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteCatalogDeviceDoc {
    pub format_version: u32,
    pub device_id: String,
    pub device_name: String,
    pub updated_at: i64,
    pub games: Vec<RemoteCatalogGameEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DagRelation {
    UpToDate,
    Ahead {
        missing_remote_snapshots: Vec<String>,
    },
    Behind {
        target_tip: String,
        from_device: String,
    },
    Diverged {
        local_tip: String,
        remote_tips: Vec<RemoteBranchRef>,
        common_ancestor: Option<String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncStatusReport {
    pub game_id: String,
    pub branch_name: String,
    pub local_tip: Option<String>,
    pub relation: DagRelation,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SyncExecutionOutcome {
    UpToDate,
    Pushed {
        tip_snapshot_id: String,
        uploaded_packs: usize,
        uploaded_objects: usize,
        uploaded_manifests: usize,
    },
    PulledFastForward {
        tip_snapshot_id: String,
        downloaded_objects: usize,
        workspace_updated: bool,
    },
    ConflictPreserved {
        local_tip: String,
        conflict_branches: Vec<String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncExecutionReport {
    pub game_id: String,
    pub branch_name: String,
    pub outcome: SyncExecutionOutcome,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConflictComparisonView {
    pub game_id: String,
    pub local_branch: String,
    pub conflict_branch: String,
    pub common_ancestor_id: Option<String>,
    pub local_tip_id: String,
    pub remote_tip_id: String,
    pub local_device_id: String,
    pub remote_device_id: String,
    pub local_updated_at: i64,
    pub remote_updated_at: i64,
    pub local_diff_from_base: SnapshotDiff,
    pub remote_diff_from_base: SnapshotDiff,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ConflictResolutionChoice {
    KeepLocalAndSupersede,
    AdoptRemoteAndSupersede,
    SplitIntoIndependentBranch { new_branch_name: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConflictResolutionResult {
    pub choice: ConflictResolutionChoice,
    pub merged_snapshot_id: Option<String>,
    pub restore_report: Option<RestoreReport>,
}

#[derive(Debug, Clone)]
pub struct BootstrapGameTarget {
    pub game_id: String,
    pub local_install_root: PathBuf,
    pub steam_id_override: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct BootstrapOptions {
    /// 将远端游戏匹配到本机对应安装目录与可选 `<steamId>` 覆盖映射
    pub local_targets: Vec<BootstrapGameTarget>,
    /// 若本机已有目标目录，是否立即拉取并恢复最新云端存档
    pub restore_saves: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BootstrapReport {
    pub discovered_remote_games: usize,
    pub registered_games: Vec<String>,
    pub restored_games: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct DeviceIdentity {
    pub device_id: String,
    pub device_name: String,
}

pub struct RemoteRepoHandle {
    pub metadata: RepoMetadata,
    pub codec: Arc<dyn PayloadCodec>,
    pub recovery_key: Option<RecoveryKey>,
}

/// 初始化或打开远端仓库（自动检测 `repo.json`，支持 E2E 口令解锁或恢复密钥解锁）
pub async fn init_or_open_remote_repo(
    storage: &dyn RemoteStorage,
    e2e_passphrase: Option<&str>,
    kdf_params: KdfParams,
) -> Result<RemoteRepoHandle, SyncError> {
    let repo_path = format!("{REPO_PREFIX}/repo.json");
    if storage.head(&repo_path).await?.is_some() {
        let raw = storage.read(&repo_path).await?;
        let metadata: RepoMetadata =
            serde_json::from_slice(&raw).map_err(|e| SyncError::Codec(e.to_string()))?;
        if metadata.e2e_enabled {
            let pass = e2e_passphrase.ok_or(SyncError::PassphraseRequired)?;
            let master = metadata.unlock_with_passphrase(pass)?;
            return Ok(RemoteRepoHandle {
                metadata,
                codec: Arc::new(AeadCodec::new(master)),
                recovery_key: None,
            });
        }
        return Ok(RemoteRepoHandle {
            metadata,
            codec: Arc::new(PlainCodec),
            recovery_key: None,
        });
    }

    // 远端尚无仓库：初始化 `repo.json`
    match e2e_passphrase {
        Some(pass) => {
            let (metadata, master, recovery) = RepoMetadata::new_encrypted(pass, kdf_params)?;
            let json = serde_json::to_vec_pretty(&metadata)
                .map_err(|e| SyncError::Codec(e.to_string()))?;
            storage.write(&repo_path, Bytes::from(json)).await?;
            Ok(RemoteRepoHandle {
                metadata,
                codec: Arc::new(AeadCodec::new(master)),
                recovery_key: Some(recovery),
            })
        }
        None => {
            let metadata = RepoMetadata::new_plain();
            let json = serde_json::to_vec_pretty(&metadata)
                .map_err(|e| SyncError::Codec(e.to_string()))?;
            storage.write(&repo_path, Bytes::from(json)).await?;
            Ok(RemoteRepoHandle {
                metadata,
                codec: Arc::new(PlainCodec),
                recovery_key: None,
            })
        }
    }
}

pub async fn unlock_remote_with_recovery_key(
    storage: &dyn RemoteStorage,
    recovery_code: &str,
) -> Result<RemoteRepoHandle, SyncError> {
    let repo_path = format!("{REPO_PREFIX}/repo.json");
    let raw = storage.read(&repo_path).await?;
    let metadata: RepoMetadata =
        serde_json::from_slice(&raw).map_err(|e| SyncError::Codec(e.to_string()))?;
    let rec = RecoveryKey::parse_grouped(recovery_code)?;
    let master = metadata.unlock_with_recovery_key(&rec)?;
    Ok(RemoteRepoHandle {
        metadata,
        codec: Arc::new(AeadCodec::new(master)),
        recovery_key: Some(rec),
    })
}

/// Commit DAG 多端同步协调器
pub struct SyncCoordinator {
    remote_id: String,
    vault: Arc<Vault>,
    storage: Arc<dyn RemoteStorage>,
    codec: Arc<dyn PayloadCodec>,
    device: DeviceIdentity,
}

impl SyncCoordinator {
    pub fn new(
        remote_id: impl Into<String>,
        vault: Arc<Vault>,
        storage: Arc<dyn RemoteStorage>,
        codec: Arc<dyn PayloadCodec>,
        device: DeviceIdentity,
    ) -> Self {
        Self {
            remote_id: remote_id.into(),
            vault,
            storage,
            codec,
            device,
        }
    }

    /// 探查当前游戏某分支与远端所有设备 ref 的 Commit DAG 拓扑关系（绝不信本地时钟）
    pub async fn inspect_sync_status(
        &self,
        game_id: &str,
        branch_name: &str,
    ) -> Result<SyncStatusReport, SyncError> {
        let local_tip = self.vault.get_branch_tip(game_id, branch_name)?;
        let remote_refs = self.list_remote_branch_refs(game_id, branch_name).await?;

        // 将远端各设备指向的未知快照 Manifest 链路补齐进本地 DAG 索引（只拉几 KB manifest，不碰大块）
        for r in &remote_refs {
            self.fetch_manifest_chain_into_local(game_id, &r.tip_snapshot_id)
                .await?;
        }

        let relation = self.compute_dag_relation(local_tip.as_deref(), &remote_refs)?;
        Ok(SyncStatusReport {
            game_id: game_id.to_string(),
            branch_name: branch_name.to_string(),
            local_tip,
            relation,
        })
    }

    /// 执行后台自动同步：
    /// - Ahead -> Packfile 块级增量推送（严格提交序：Pack -> Index -> Manifest -> Ref）
    /// - Behind -> 按需拉取缺失块（Range 或整包缓存）并仅在工作区干净时快进更新磁盘
    /// - Diverged -> 绝不静默覆写！保留 `conflict/<device>-<ts>` 分支交由用户二选一
    pub async fn sync_game_auto(
        &self,
        game_id: &str,
        branch_name: &str,
    ) -> Result<SyncExecutionReport, SyncError> {
        let status = self.inspect_sync_status(game_id, branch_name).await?;
        let outcome = match status.relation {
            DagRelation::UpToDate => SyncExecutionOutcome::UpToDate,
            DagRelation::Ahead {
                missing_remote_snapshots,
            } => {
                let local_tip = status
                    .local_tip
                    .ok_or_else(|| SyncError::Storage("Ahead 状态缺少 local_tip".into()))?;
                self.push_incremental(game_id, branch_name, &local_tip, &missing_remote_snapshots)
                    .await?
            }
            DagRelation::Behind { target_tip, .. } => {
                let downloaded_objects = self
                    .ensure_snapshot_objects_local(game_id, &target_tip)
                    .await?;
                let is_dirty = self
                    .vault
                    .inspect_workspace_diff(game_id)
                    .map(|d| d.has_changes)
                    .unwrap_or(false);
                let workspace_updated = if !is_dirty {
                    let game = self.vault.get_game(game_id)?;
                    self.vault
                        .upsert_branch_tip(game_id, branch_name, &target_tip, false)?;
                    if game.active_branch == branch_name {
                        self.vault.restore_snapshot(game_id, &target_tip)?;
                    }
                    true
                } else {
                    // 磁盘存在未提交脏档：拉入对象与元数据，但绝不静默覆盖用户磁盘
                    self.vault
                        .upsert_branch_tip(game_id, branch_name, &target_tip, false)?;
                    false
                };
                // 同步更新本机远端 ref，宣告已追平
                self.write_local_device_ref(game_id, branch_name, &target_tip)
                    .await?;
                self.vault.upsert_sync_ref(
                    &self.remote_id,
                    self.storage.driver_name(),
                    self.codec.is_encrypted(),
                    game_id,
                    branch_name,
                    Some(&target_tip),
                )?;
                SyncExecutionOutcome::PulledFastForward {
                    tip_snapshot_id: target_tip,
                    downloaded_objects,
                    workspace_updated,
                }
            }
            DagRelation::Diverged {
                local_tip,
                remote_tips,
                ..
            } => {
                // 先确保本地提交也已安全备份上云（写本机独立 ref，绝不碰其他设备的 ref！）
                let remote_manifests = self.list_remote_manifest_ids(game_id).await?;
                let local_missing = self.collect_unpushed_chain(&local_tip, &remote_manifests)?;
                if !local_missing.is_empty() {
                    let _ = self
                        .push_incremental(game_id, branch_name, &local_tip, &local_missing)
                        .await?;
                }

                // 拉取所有分叉远端分支的缺失对象并在本地保留独立冲突分支
                let mut conflict_branches = Vec::new();
                for r in remote_tips {
                    if r.tip_snapshot_id == local_tip {
                        continue;
                    }
                    let _ = self
                        .ensure_snapshot_objects_local(game_id, &r.tip_snapshot_id)
                        .await?;
                    let c_branch = format!(
                        "conflict/{}-{}",
                        sanitize_slug(&r.device_id),
                        r.updated_at
                    );
                    self.vault
                        .upsert_branch_tip(game_id, &c_branch, &r.tip_snapshot_id, true)?;
                    conflict_branches.push(c_branch);
                }

                SyncExecutionOutcome::ConflictPreserved {
                    local_tip,
                    conflict_branches,
                }
            }
        };

        Ok(SyncExecutionReport {
            game_id: game_id.to_string(),
            branch_name: branch_name.to_string(),
            outcome,
        })
    }

    pub fn build_conflict_comparison(
        &self,
        game_id: &str,
        local_branch: &str,
        conflict_branch: &str,
    ) -> Result<ConflictComparisonView, SyncError> {
        let local_tip_id = self
            .vault
            .get_branch_tip(game_id, local_branch)?
            .ok_or_else(|| {
                SyncError::InvalidConflictState(format!("本地分支 `{local_branch}` 不存在"))
            })?;
        let remote_tip_id = self
            .vault
            .get_branch_tip(game_id, conflict_branch)?
            .ok_or_else(|| {
                SyncError::InvalidConflictState(format!("冲突分支 `{conflict_branch}` 不存在"))
            })?;

        let local_m = self.vault.get_snapshot_manifest(&local_tip_id)?;
        let remote_m = self.vault.get_snapshot_manifest(&remote_tip_id)?;
        let common_ancestor_id = self
            .vault
            .find_common_ancestor(&local_tip_id, &remote_tip_id)?;

        let (local_diff, remote_diff) = match &common_ancestor_id {
            Some(base_id) => (
                self.vault.diff_snapshots(base_id, &local_tip_id)?,
                self.vault.diff_snapshots(base_id, &remote_tip_id)?,
            ),
            None => (
                gamesaver_save_vault::compute_manifest_diff(None, &local_m),
                gamesaver_save_vault::compute_manifest_diff(None, &remote_m),
            ),
        };

        Ok(ConflictComparisonView {
            game_id: game_id.to_string(),
            local_branch: local_branch.to_string(),
            conflict_branch: conflict_branch.to_string(),
            common_ancestor_id,
            local_tip_id,
            remote_tip_id,
            local_device_id: local_m.device_id,
            remote_device_id: remote_m.device_id,
            local_updated_at: local_m.created_at,
            remote_updated_at: remote_m.created_at,
            local_diff_from_base: local_diff,
            remote_diff_from_base: remote_diff,
        })
    }

    /// 非破坏性冲突解决：无论选哪种策略，另一条线的快照都永久保留在 DAG 历史中
    pub async fn resolve_conflict(
        &self,
        game_id: &str,
        local_branch: &str,
        conflict_branch: &str,
        choice: ConflictResolutionChoice,
    ) -> Result<ConflictResolutionResult, SyncError> {
        let local_tip = self
            .vault
            .get_branch_tip(game_id, local_branch)?
            .ok_or_else(|| SyncError::InvalidConflictState(local_branch.to_string()))?;
        let remote_tip = self
            .vault
            .get_branch_tip(game_id, conflict_branch)?
            .ok_or_else(|| SyncError::InvalidConflictState(conflict_branch.to_string()))?;

        match choice.clone() {
            ConflictResolutionChoice::KeepLocalAndSupersede => {
                let merged = self
                    .vault
                    .commit_conflict_merge_snapshot(ConflictMergeRequest {
                        game_id: game_id.to_string(),
                        branch_name: local_branch.to_string(),
                        parent_id: local_tip.clone(),
                        second_parent_id: remote_tip.clone(),
                        content_source_snapshot_id: local_tip.clone(),
                        device_id: self.device.device_id.clone(),
                        note: Some(format!("解决冲突：保留本机并合并 {conflict_branch} 血缘")),
                    })?;
                self.vault.delete_branch(game_id, conflict_branch)?;
                let _ = self
                    .push_incremental(
                        game_id,
                        local_branch,
                        &merged.snapshot_id,
                        std::slice::from_ref(&merged.snapshot_id),
                    )
                    .await?;
                Ok(ConflictResolutionResult {
                    choice,
                    merged_snapshot_id: Some(merged.snapshot_id),
                    restore_report: None,
                })
            }
            ConflictResolutionChoice::AdoptRemoteAndSupersede => {
                let _ = self.ensure_snapshot_objects_local(game_id, &remote_tip).await?;
                let restore = self.vault.restore_snapshot(game_id, &remote_tip)?;
                let merged = self
                    .vault
                    .commit_conflict_merge_snapshot(ConflictMergeRequest {
                        game_id: game_id.to_string(),
                        branch_name: local_branch.to_string(),
                        parent_id: local_tip.clone(),
                        second_parent_id: remote_tip.clone(),
                        content_source_snapshot_id: remote_tip.clone(),
                        device_id: self.device.device_id.clone(),
                        note: Some(format!("解决冲突：采纳远端 {conflict_branch} 并合并血缘")),
                    })?;
                self.vault.delete_branch(game_id, conflict_branch)?;
                let _ = self
                    .push_incremental(
                        game_id,
                        local_branch,
                        &merged.snapshot_id,
                        std::slice::from_ref(&merged.snapshot_id),
                    )
                    .await?;
                Ok(ConflictResolutionResult {
                    choice,
                    merged_snapshot_id: Some(merged.snapshot_id),
                    restore_report: Some(restore),
                })
            }
            ConflictResolutionChoice::SplitIntoIndependentBranch { new_branch_name } => {
                self.vault
                    .rename_branch(game_id, conflict_branch, &new_branch_name, true)?;
                self.write_local_device_ref(game_id, &new_branch_name, &remote_tip)
                    .await?;
                Ok(ConflictResolutionResult {
                    choice: ConflictResolutionChoice::SplitIntoIndependentBranch { new_branch_name },
                    merged_snapshot_id: None,
                    restore_report: None,
                })
            }
        }
    }

    /// 将当前设备的游戏清单与生效规则写入设备专属 `catalog/device__<id>.json`（无锁并发安全）
    pub async fn publish_device_catalog(&self) -> Result<usize, SyncError> {
        let games = self.vault.list_games()?;
        let mut entries = Vec::with_capacity(games.len());
        for g in games {
            let rule_yaml = self
                .vault
                .get_active_rule(&g.game_id)
                .ok()
                .and_then(|r| serde_yaml::to_string(&r).ok());
            entries.push(RemoteCatalogGameEntry {
                game_id: g.game_id,
                display_name: g.display_name,
                executable_rel: g.executable_rel.to_string_lossy().replace('\\', "/"),
                platform_source: g.platform_source,
                platform_app_id: g.platform_app_id,
                active_branch: g.active_branch,
                rule_yaml,
            });
        }
        let count = entries.len();
        let doc = RemoteCatalogDeviceDoc {
            format_version: 1,
            device_id: self.device.device_id.clone(),
            device_name: self.device.device_name.clone(),
            updated_at: now_unix(),
            games: entries,
        };
        let path = format!(
            "{REPO_PREFIX}/catalog/device__{}.json",
            sanitize_slug(&self.device.device_id)
        );
        let raw = serde_json::to_vec(&doc).map_err(|e| SyncError::Codec(e.to_string()))?;
        let wire = self.codec.encode(&path, &raw)?;
        self.storage.write(&path, wire).await?;
        Ok(count)
    }

    /// 新机器冷启动导入：读取远端所有设备目录，为已匹配本机路径的游戏注册实体、导入规则、写入 `<steamId>` 映射并拉取最新存档
    pub async fn bootstrap_new_machine(
        &self,
        opts: BootstrapOptions,
    ) -> Result<BootstrapReport, SyncError> {
        let catalog_dir = format!("{REPO_PREFIX}/catalog");
        let files = self.storage.list(&catalog_dir).await?;
        let mut merged_games: HashMap<String, (i64, RemoteCatalogGameEntry)> = HashMap::new();

        for entry in files {
            if entry.is_dir || !entry.path.ends_with(".json") {
                continue;
            }
            let wire = self.storage.read(&entry.path).await?;
            let plain = self.codec.decode(&entry.path, &wire)?;
            let doc: RemoteCatalogDeviceDoc =
                serde_json::from_slice(&plain).map_err(|e| SyncError::Codec(e.to_string()))?;
            for g in doc.games {
                let replace = merged_games
                    .get(&g.game_id)
                    .map(|(ts, _)| doc.updated_at >= *ts)
                    .unwrap_or(true);
                if replace {
                    merged_games.insert(g.game_id.clone(), (doc.updated_at, g));
                }
            }
        }

        let targets_by_id: HashMap<&str, &BootstrapGameTarget> = opts
            .local_targets
            .iter()
            .map(|t| (t.game_id.as_str(), t))
            .collect();

        let mut registered_games = Vec::new();
        let mut restored_games = Vec::new();

        for (game_id, (_, remote_game)) in &merged_games {
            let Some(target) = targets_by_id.get(game_id.as_str()) else {
                continue;
            };
            let platform_source = parse_platform_source(&remote_game.platform_source);
            self.vault.register_game(RegisterGameRequest {
                game_id: game_id.clone(),
                display_name: remote_game.display_name.clone(),
                install_root: target.local_install_root.clone(),
                executable_rel: PathBuf::from(&remote_game.executable_rel),
                platform_source,
                platform_app_id: remote_game.platform_app_id.clone(),
            })?;
            if let Some(sid) = &target.steam_id_override {
                self.vault
                    .set_steam_id_override(game_id, Some(sid.as_str()))?;
            }
            if let Some(yaml) = &remote_game.rule_yaml {
                let doc: SaveRuleDocument =
                    serde_yaml::from_str(yaml).map_err(|e| SyncError::Codec(e.to_string()))?;
                self.vault.set_active_rule(game_id, doc)?;
            }
            registered_games.push(game_id.clone());

            if opts.restore_saves {
                let rep = self
                    .sync_game_auto(game_id, &remote_game.active_branch)
                    .await?;
                if matches!(
                    rep.outcome,
                    SyncExecutionOutcome::PulledFastForward {
                        workspace_updated: true,
                        ..
                    }
                ) {
                    restored_games.push(game_id.clone());
                }
            }
        }

        registered_games.sort();
        restored_games.sort();
        Ok(BootstrapReport {
            discovered_remote_games: merged_games.len(),
            registered_games,
            restored_games,
        })
    }

    /// 严格提交序增量上传：1) 差量 Packfile + .idx → 2) 拓扑序 Manifest → 3) 本机专属 .ref
    async fn push_incremental(
        &self,
        game_id: &str,
        branch_name: &str,
        local_tip: &str,
        snapshots_to_upload: &[String],
    ) -> Result<SyncExecutionOutcome, SyncError> {
        let remote_idx_map = self.load_remote_pack_indices(game_id).await?;
        let remote_existing_hashes: HashSet<&str> =
            remote_idx_map.keys().map(String::as_str).collect();

        // 收集待上传快照所需的全部缺失 CAS 对象（去重）
        let mut missing_entries = Vec::new();
        let mut seen_missing = HashSet::new();
        for sid in snapshots_to_upload {
            for (hash, kind) in self.vault.collect_snapshot_objects(sid)? {
                if !remote_existing_hashes.contains(hash.as_str()) && seen_missing.insert(hash.clone())
                {
                    let zstd_payload = self.vault.cas().read_raw_compressed(&hash)?;
                    missing_entries.push(PackInputEntry {
                        object_hash: hash,
                        kind,
                        zstd_payload,
                    });
                }
            }
        }

        let uploaded_objects = missing_entries.len();
        let packs = build_packs(missing_entries, self.storage.capabilities().target_pack_bytes)?;
        let uploaded_packs = packs.len();

        // Step 1: 上传所有新 Packfile 与 .idx
        for pack in packs {
            let pack_path = format!("{REPO_PREFIX}/games/{game_id}/packs/{}.gsp", pack.pack_hash);
            let idx_path = format!("{REPO_PREFIX}/games/{game_id}/packs/{}.idx", pack.pack_hash);
            let enc_pack = self.codec.encode(&pack_path, &pack.pack_bytes)?;
            self.storage.write(&pack_path, enc_pack).await?;

            let idx_raw = encode_pack_index(&pack.index)?;
            let enc_idx = self.codec.encode(&idx_path, &idx_raw)?;
            self.storage.write(&idx_path, enc_idx).await?;
        }

        // Step 2: 按父先于子顺序上传缺失 Manifest
        let mut uploaded_manifests = 0usize;
        for sid in snapshots_to_upload {
            let m_path = format!("{REPO_PREFIX}/games/{game_id}/manifests/{sid}.gsm");
            if self.storage.head(&m_path).await?.is_some() {
                continue;
            }
            let manifest = self.vault.get_snapshot_manifest(sid)?;
            let raw = manifest.encode_compressed()?;
            let wire = self.codec.encode(&m_path, &raw)?;
            self.storage.write(&m_path, wire).await?;
            uploaded_manifests += 1;
        }

        // Step 3: 最后一步才更新本机专属 .ref（中途断网可 100% 幂等续传）
        self.write_local_device_ref(game_id, branch_name, local_tip)
            .await?;
        self.vault.upsert_sync_ref(
            &self.remote_id,
            self.storage.driver_name(),
            self.codec.is_encrypted(),
            game_id,
            branch_name,
            Some(local_tip),
        )?;

        Ok(SyncExecutionOutcome::Pushed {
            tip_snapshot_id: local_tip.to_string(),
            uploaded_packs,
            uploaded_objects,
            uploaded_manifests,
        })
    }

    async fn write_local_device_ref(
        &self,
        game_id: &str,
        branch_name: &str,
        tip_snapshot_id: &str,
    ) -> Result<(), SyncError> {
        let recent_ancestors = self.vault.recent_ancestors(tip_snapshot_id, 8)?;
        let r = RemoteBranchRef {
            format_version: 1,
            game_id: game_id.to_string(),
            branch_name: branch_name.to_string(),
            device_id: self.device.device_id.clone(),
            device_name: self.device.device_name.clone(),
            tip_snapshot_id: tip_snapshot_id.to_string(),
            recent_ancestors,
            updated_at: now_unix(),
        };
        let path = format!(
            "{REPO_PREFIX}/games/{game_id}/refs/{}__{}.ref",
            sanitize_slug(branch_name),
            sanitize_slug(&self.device.device_id)
        );
        let raw = serde_json::to_vec(&r).map_err(|e| SyncError::Codec(e.to_string()))?;
        let wire = self.codec.encode(&path, &raw)?;
        self.storage.write(&path, wire).await?;
        Ok(())
    }

    async fn list_remote_branch_refs(
        &self,
        game_id: &str,
        branch_name: &str,
    ) -> Result<Vec<RemoteBranchRef>, SyncError> {
        let refs_dir = format!("{REPO_PREFIX}/games/{game_id}/refs");
        let entries = self.storage.list(&refs_dir).await?;
        let prefix = format!("{}__", sanitize_slug(branch_name));
        let mut out = Vec::new();
        for e in entries {
            if e.is_dir || !e.path.ends_with(".ref") {
                continue;
            }
            let file_name = e.path.rsplit('/').next().unwrap_or("");
            if !file_name.starts_with(&prefix) {
                continue;
            }
            let wire = self.storage.read(&e.path).await?;
            let plain = self.codec.decode(&e.path, &wire)?;
            let parsed: RemoteBranchRef =
                serde_json::from_slice(&plain).map_err(|err| SyncError::Codec(err.to_string()))?;
            if parsed.branch_name == branch_name {
                out.push(parsed);
            }
        }
        Ok(out)
    }

    async fn list_remote_manifest_ids(&self, game_id: &str) -> Result<HashSet<String>, SyncError> {
        let dir = format!("{REPO_PREFIX}/games/{game_id}/manifests");
        let entries = self.storage.list(&dir).await?;
        let mut ids = HashSet::new();
        for e in entries {
            if !e.is_dir {
                if let Some(stem) = e
                    .path
                    .rsplit('/')
                    .next()
                    .and_then(|n| n.strip_suffix(".gsm"))
                {
                    ids.insert(stem.to_string());
                }
            }
        }
        Ok(ids)
    }

    /// 沿父链按需拉取远端缺失的 Manifest 并以父先于子顺序写入本地 SQLite DAG
    async fn fetch_manifest_chain_into_local(
        &self,
        game_id: &str,
        tip_id: &str,
    ) -> Result<(), SyncError> {
        if self.vault.has_snapshot(tip_id)? {
            return Ok(());
        }
        let mut fetched: Vec<(String, SnapshotManifest)> = Vec::new();
        let mut queue = VecDeque::from([tip_id.to_string()]);
        let mut visited = HashSet::new();

        while let Some(sid) = queue.pop_front() {
            if !visited.insert(sid.clone()) || self.vault.has_snapshot(&sid)? {
                continue;
            }
            let m_path = format!("{REPO_PREFIX}/games/{game_id}/manifests/{sid}.gsm");
            let wire = self.storage.read(&m_path).await?;
            let plain = self.codec.decode(&m_path, &wire)?;
            let manifest = SnapshotManifest::decode_compressed(&plain)?;
            if let Some(p1) = &manifest.parent_id {
                if !self.vault.has_snapshot(p1)? {
                    queue.push_back(p1.clone());
                }
            }
            if let Some(p2) = &manifest.second_parent_id {
                if !self.vault.has_snapshot(p2)? {
                    queue.push_back(p2.clone());
                }
            }
            fetched.push((sid, manifest));
        }

        // 逆序（祖先在前、子孙在后）写入 SQLite，保证外键全部联通
        fetched.reverse();
        for (_, m) in fetched {
            self.vault
                .import_remote_snapshot_manifest(m, Some("cloud_import".to_string()))?;
        }
        Ok(())
    }

    /// 确保目标快照所需的所有 CAS 对象都已在本地磁盘上（智能利用 Range 直取或整包缓存）
    async fn ensure_snapshot_objects_local(
        &self,
        game_id: &str,
        snapshot_id: &str,
    ) -> Result<usize, SyncError> {
        let manifest = self.vault.get_snapshot_manifest(snapshot_id)?;
        let mut needed: Vec<(String, CasObjectKind)> = Vec::new();
        let mut chunk_lists_to_expand = Vec::new();

        for f in &manifest.files {
            match &f.storage {
                gamesaver_save_vault::ObjectStorageRef::WholeFile { object_hash } => {
                    if !self.vault.cas().exists(object_hash) {
                        needed.push((object_hash.clone(), CasObjectKind::WholeFile));
                    }
                }
                gamesaver_save_vault::ObjectStorageRef::Chunked { chunk_list_hash, .. } => {
                    if !self.vault.cas().exists(chunk_list_hash) {
                        needed.push((chunk_list_hash.clone(), CasObjectKind::ChunkList));
                    }
                    chunk_lists_to_expand.push(chunk_list_hash.clone());
                }
            }
        }
        for r in &manifest.registries {
            if !self.vault.cas().exists(&r.tree_hash) {
                needed.push((r.tree_hash.clone(), CasObjectKind::RegistryTree));
            }
        }

        let mut downloaded = 0usize;
        let mut pack_cache: HashMap<String, HashMap<String, Vec<u8>>> = HashMap::new();
        let idx_map = if !needed.is_empty() || !chunk_lists_to_expand.is_empty() {
            self.load_remote_pack_indices(game_id).await?
        } else {
            HashMap::new()
        };

        // 第一轮：先拉回 WholeFile / RegistryTree / ChunkList
        downloaded += self
            .download_objects_from_packs(game_id, &needed, &idx_map, &mut pack_cache)
            .await?;

        // 第二轮：展开所有 ChunkList 并拉取缺失的分块 Chunk（命中同一 Packfile 时直接走内存缓存）
        let mut missing_chunks = Vec::new();
        let mut seen_chunks = HashSet::new();
        for cl_hash in chunk_lists_to_expand {
            let raw = self.vault.cas().read_verified_bytes(&cl_hash)?;
            let list: gamesaver_save_vault::ChunkList =
                postcard::from_bytes(&raw).map_err(|e| SyncError::Codec(e.to_string()))?;
            for c in list.chunks {
                if !self.vault.cas().exists(&c.hash) && seen_chunks.insert(c.hash.clone()) {
                    missing_chunks.push((c.hash, CasObjectKind::Chunk));
                }
            }
        }
        downloaded += self
            .download_objects_from_packs(game_id, &missing_chunks, &idx_map, &mut pack_cache)
            .await?;

        Ok(downloaded)
    }

    async fn download_objects_from_packs(
        &self,
        game_id: &str,
        targets: &[(String, CasObjectKind)],
        idx_map: &HashMap<String, (String, PackIndexEntry)>,
        pack_cache: &mut HashMap<String, HashMap<String, Vec<u8>>>,
    ) -> Result<usize, SyncError> {
        let can_range_direct =
            self.storage.capabilities().supports_range_read && !self.codec.is_encrypted();
        let mut downloaded = 0usize;

        for (hash, kind) in targets {
            if self.vault.cas().exists(hash) {
                continue;
            }
            let (pack_hash, entry) = idx_map
                .get(hash)
                .ok_or_else(|| SyncError::NotFound(format!("远端索引中缺少对象 {hash}")))?;
            let pack_path = format!("{REPO_PREFIX}/games/{game_id}/packs/{pack_hash}.gsp");

            let zstd_bytes = if can_range_direct {
                self.storage
                    .read_range(&pack_path, entry.payload_offset, entry.stored_len as u64)
                    .await?
                    .to_vec()
            } else {
                // 加密包或不支持 Range 的后端（百度网盘）：每个 Packfile 只拉一次并完整解包缓存
                if !pack_cache.contains_key(pack_hash) {
                    let wire = self.storage.read(&pack_path).await?;
                    let plain = self.codec.decode(&pack_path, &wire)?;
                    let unpacked = verify_and_unpack_all(&plain)?;
                    let map: HashMap<String, Vec<u8>> = unpacked
                        .into_iter()
                        .map(|u| (u.object_hash, u.zstd_payload))
                        .collect();
                    pack_cache.insert(pack_hash.clone(), map);
                }
                pack_cache
                    .get(pack_hash)
                    .and_then(|m| m.get(hash))
                    .cloned()
                    .ok_or_else(|| SyncError::CorruptedPack(format!("包内缺少对象 {hash}")))?
            };

            self.vault
                .cas()
                .put_raw_compressed_verified(*kind, hash, &zstd_bytes)?;
            downloaded += 1;
        }
        Ok(downloaded)
    }

    async fn load_remote_pack_indices(
        &self,
        game_id: &str,
    ) -> Result<HashMap<String, (String, PackIndexEntry)>, SyncError> {
        let packs_dir = format!("{REPO_PREFIX}/games/{game_id}/packs");
        let entries = self.storage.list(&packs_dir).await?;
        let mut object_to_pack = HashMap::new();
        for e in entries {
            if e.is_dir || !e.path.ends_with(".idx") {
                continue;
            }
            let wire = self.storage.read(&e.path).await?;
            let plain = self.codec.decode(&e.path, &wire)?;
            let idx: PackIndex = decode_pack_index(&plain)?;
            for item in idx.entries {
                object_to_pack.insert(item.object_hash.clone(), (idx.pack_hash.clone(), item));
            }
        }
        Ok(object_to_pack)
    }

    fn compute_dag_relation(
        &self,
        local_tip: Option<&str>,
        remote_refs: &[RemoteBranchRef],
    ) -> Result<DagRelation, SyncError> {
        let mut all_tips: Vec<String> = Vec::new();
        let mut seen = HashSet::new();
        if let Some(lt) = local_tip {
            if seen.insert(lt.to_string()) {
                all_tips.push(lt.to_string());
            }
        }
        for r in remote_refs {
            if seen.insert(r.tip_snapshot_id.clone()) {
                all_tips.push(r.tip_snapshot_id.clone());
            }
        }

        if all_tips.is_empty() {
            return Ok(DagRelation::UpToDate);
        }

        // 计算活跃前沿集合 Frontier：剔除任何是集合中其他节点严格祖先的旧指针
        let mut frontier: Vec<String> = Vec::new();
        for cand in &all_tips {
            let mut is_strict_ancestor_of_other = false;
            for other in &all_tips {
                if cand != other && self.vault.is_ancestor(cand, other)? {
                    is_strict_ancestor_of_other = true;
                    break;
                }
            }
            if !is_strict_ancestor_of_other {
                frontier.push(cand.clone());
            }
        }

        if frontier.len() == 1 {
            let winner = &frontier[0];
            if local_tip == Some(winner.as_str()) {
                let all_remote_match = !remote_refs.is_empty()
                    && remote_refs.iter().all(|r| r.tip_snapshot_id == *winner)
                    && remote_refs.iter().any(|r| r.device_id == self.device.device_id);
                if all_remote_match {
                    return Ok(DagRelation::UpToDate);
                }
                let remote_known: HashSet<String> = remote_refs
                    .iter()
                    .map(|r| r.tip_snapshot_id.clone())
                    .collect();
                let missing = self.collect_unpushed_chain(winner, &remote_known)?;
                return Ok(DagRelation::Ahead {
                    missing_remote_snapshots: missing,
                });
            }
            let from_device = remote_refs
                .iter()
                .find(|r| r.tip_snapshot_id == *winner)
                .map(|r| r.device_name.clone())
                .unwrap_or_else(|| "remote".to_string());
            return Ok(DagRelation::Behind {
                target_tip: winner.clone(),
                from_device,
            });
        }

        // |Frontier| >= 2 -> 真分叉冲突！
        let local_id = local_tip
            .map(ToString::to_string)
            .unwrap_or_else(|| frontier[0].clone());
        let remote_frontier_refs: Vec<RemoteBranchRef> = remote_refs
            .iter()
            .filter(|r| frontier.contains(&r.tip_snapshot_id) && r.tip_snapshot_id != local_id)
            .cloned()
            .collect();
        let common_ancestor = if let Some(first_remote) = remote_frontier_refs.first() {
            self.vault
                .find_common_ancestor(&local_id, &first_remote.tip_snapshot_id)?
        } else {
            None
        };

        Ok(DagRelation::Diverged {
            local_tip: local_id,
            remote_tips: remote_frontier_refs,
            common_ancestor,
        })
    }

    /// 收集从 `tip` 往上直到遇到已存在于 `stop_set` 的全部本地提交（父在前、子在后拓扑序）
    fn collect_unpushed_chain(
        &self,
        tip_id: &str,
        stop_set: &HashSet<String>,
    ) -> Result<Vec<String>, SyncError> {
        let mut chain = Vec::new();
        let mut visited = HashSet::new();
        let mut queue = VecDeque::from([tip_id.to_string()]);
        while let Some(curr) = queue.pop_front() {
            if !visited.insert(curr.clone()) || stop_set.contains(&curr) {
                continue;
            }
            let m = self.vault.get_snapshot_manifest(&curr)?;
            if let Some(p1) = m.parent_id {
                if !stop_set.contains(&p1) && self.vault.has_snapshot(&p1)? {
                    queue.push_back(p1);
                }
            }
            if let Some(p2) = m.second_parent_id {
                if !stop_set.contains(&p2) && self.vault.has_snapshot(&p2)? {
                    queue.push_back(p2);
                }
            }
            chain.push(curr);
        }
        chain.reverse();
        Ok(chain)
    }
}

fn sanitize_slug(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn parse_platform_source(s: &str) -> PlatformSource {
    match s {
        "steam" => PlatformSource::Steam,
        "epic" => PlatformSource::Epic,
        "gog" => PlatformSource::Gog,
        "managed_body" => PlatformSource::ManagedBody,
        _ => PlatformSource::Local,
    }
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}
