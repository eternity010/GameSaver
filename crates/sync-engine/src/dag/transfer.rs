use super::{
    now_unix, sanitize_slug, DagRelation, RemoteBranchRef, SyncCoordinator, SyncExecutionOutcome,
    SyncExecutionReport, SyncStatusReport, REPO_PREFIX,
};
use crate::error::SyncError;
use crate::pack::{
    build_packs, decode_pack_index, encode_pack_index, verify_and_unpack_all, PackIndex,
    PackIndexEntry, PackInputEntry,
};
use gamesaver_save_vault::{CasImportPin, CasObjectKind, SnapshotManifest};
use std::collections::{HashMap, HashSet, VecDeque};

impl SyncCoordinator {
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
                let mut cas_pin = self.vault.begin_cas_import_pin();
                let downloaded_objects = self
                    .ensure_snapshot_objects_local(game_id, &target_tip, &mut cas_pin)
                    .await?;
                let is_dirty = self
                    .vault
                    .inspect_workspace_diff(game_id)
                    .map(|d| d.has_changes)
                    .unwrap_or(true);
                let workspace_updated = if !is_dirty {
                    let game = self.vault.get_game(game_id)?;
                    self.vault
                        .upsert_branch_tip(game_id, branch_name, &target_tip, false)?;
                    let restored = if game.active_branch == branch_name {
                        self.vault.restore_snapshot_for_fresh_install(
                            game_id,
                            &target_tip,
                            &self.device.device_id,
                        )?;
                        true
                    } else {
                        false
                    };
                    // 仅在工作区干净时才更新本机远端 ref 与 sync_ref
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
                    restored
                } else {
                    // 磁盘存在未提交脏档：绝不推进 branch tip / 远端 ref / sync_ref，
                    // 保持本地父链真实，待用户提交后正常进入分叉裁决或清理后再快进
                    false
                };
                drop(cas_pin);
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
                // 先确保本地提交也已安全备份上云；若全新设备尚无本地分支指针（遇到远端双机分叉），则先落位本地基准分支
                let mut cas_pin = self.vault.begin_cas_import_pin();
                if self.vault.get_branch_tip(game_id, branch_name)?.is_none() {
                    let _ = self
                        .ensure_snapshot_objects_local(game_id, &local_tip, &mut cas_pin)
                        .await?;
                    self.vault
                        .upsert_branch_tip(game_id, branch_name, &local_tip, false)?;
                } else {
                    let remote_manifests = self.list_remote_manifest_ids(game_id).await?;
                    let local_missing = self.collect_unpushed_chain(&local_tip, &remote_manifests)?;
                    if !local_missing.is_empty() {
                        let _ = self
                            .push_incremental(game_id, branch_name, &local_tip, &local_missing)
                            .await?;
                    }
                }

                // 拉取所有分叉远端分支的缺失对象并在本地保留独立冲突分支（绝不对本机自身旧 ref 建冲突分支）
                let mut conflict_branches = Vec::new();
                for r in remote_tips {
                    if r.tip_snapshot_id == local_tip || r.device_id == self.device.device_id {
                        continue;
                    }
                    let _ = self
                        .ensure_snapshot_objects_local(game_id, &r.tip_snapshot_id, &mut cas_pin)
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
                drop(cas_pin);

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


    pub(super) async fn push_incremental(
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

    pub(super) async fn write_local_device_ref(
        &self,
        game_id: &str,
        branch_name: &str,
        tip_snapshot_id: &str,
    ) -> Result<(), SyncError> {
        let recent_ancestors = self.vault.recent_ancestors(tip_snapshot_id, 32)?;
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

    pub(super) async fn list_remote_branch_refs(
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

    pub(super) async fn list_remote_manifest_ids(&self, game_id: &str) -> Result<HashSet<String>, SyncError> {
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
    pub(super) async fn fetch_manifest_chain_into_local(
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
            let wire = match self.storage.read(&m_path).await {
                Ok(b) => b,
                // 若中段已被旧设备保留策略剪枝的中间热备未上云，非 tip 祖先允许优雅截断，避免整链拉取失败
                Err(SyncError::NotFound(_)) if sid != tip_id => continue,
                Err(e) => return Err(e),
            };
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
    pub(super) async fn ensure_snapshot_objects_local(
        &self,
        game_id: &str,
        snapshot_id: &str,
        cas_pin: &mut CasImportPin,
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
            .download_objects_from_packs(game_id, &needed, &idx_map, &mut pack_cache, cas_pin)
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
            .download_objects_from_packs(
                game_id,
                &missing_chunks,
                &idx_map,
                &mut pack_cache,
                cas_pin,
            )
            .await?;

        Ok(downloaded)
    }

    async fn download_objects_from_packs(
        &self,
        game_id: &str,
        targets: &[(String, CasObjectKind)],
        idx_map: &HashMap<String, (String, PackIndexEntry)>,
        pack_cache: &mut HashMap<String, HashMap<String, Vec<u8>>>,
        cas_pin: &mut CasImportPin,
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
                .put_cas_object_pinned(cas_pin, *kind, hash, &zstd_bytes)?;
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

    fn is_ancestor_with_refs(
        &self,
        ancestor: &str,
        descendant: &str,
        remote_refs: &[RemoteBranchRef],
    ) -> Result<bool, SyncError> {
        if ancestor == descendant || self.vault.is_ancestor(ancestor, descendant)? {
            return Ok(true);
        }
        // 当发送端中段 autosave 曾被剪枝时，借助 .ref 附带的 recent_ancestors 仍可精确识别祖先关系
        Ok(remote_refs
            .iter()
            .any(|r| r.tip_snapshot_id == descendant && r.recent_ancestors.iter().any(|a| a == ancestor)))
    }

    fn compute_dag_relation(
        &self,
        local_tip: Option<&str>,
        remote_refs: &[RemoteBranchRef],
    ) -> Result<DagRelation, SyncError> {
        let self_remote_ref = remote_refs
            .iter()
            .find(|r| r.device_id == self.device.device_id);
        let other_device_refs: Vec<&RemoteBranchRef> = remote_refs
            .iter()
            .filter(|r| r.device_id != self.device.device_id)
            .collect();

        // 单机模式（远端无其他设备 ref）：本机只可能与自身旧 ref 构成 UpToDate / Behind / Ahead，绝不可自冲突
        if other_device_refs.is_empty() {
            return match (local_tip, self_remote_ref) {
                (None, None) => Ok(DagRelation::UpToDate),
                (None, Some(sr)) => Ok(DagRelation::Behind {
                    target_tip: sr.tip_snapshot_id.clone(),
                    from_device: sr.device_name.clone(),
                }),
                (Some(lt), Some(sr)) if sr.tip_snapshot_id == lt => Ok(DagRelation::UpToDate),
                (Some(lt), Some(sr))
                    if self.is_ancestor_with_refs(lt, &sr.tip_snapshot_id, remote_refs)? =>
                {
                    Ok(DagRelation::Behind {
                        target_tip: sr.tip_snapshot_id.clone(),
                        from_device: sr.device_name.clone(),
                    })
                }
                (Some(lt), _) => {
                    let remote_known: HashSet<String> = self_remote_ref
                        .map(|r| r.tip_snapshot_id.clone())
                        .into_iter()
                        .collect();
                    let missing = self.collect_unpushed_chain(lt, &remote_known)?;
                    Ok(DagRelation::Ahead {
                        missing_remote_snapshots: missing,
                    })
                }
            };
        }

        // 多机模式：前沿比较只纳入本机 local_tip 与其他设备的 remote refs（剔除本机陈旧 ref 防止伪自冲突）
        let mut all_tips: Vec<String> = Vec::new();
        let mut seen = HashSet::new();
        if let Some(lt) = local_tip {
            if seen.insert(lt.to_string()) {
                all_tips.push(lt.to_string());
            }
        }
        for r in &other_device_refs {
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
                if cand != other && self.is_ancestor_with_refs(cand, other, remote_refs)? {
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
                if self_remote_ref.map(|r| r.tip_snapshot_id == *winner).unwrap_or(false) {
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
            let from_device = other_device_refs
                .iter()
                .find(|r| r.tip_snapshot_id == *winner)
                .map(|r| r.device_name.clone())
                .unwrap_or_else(|| "remote".to_string());
            return Ok(DagRelation::Behind {
                target_tip: winner.clone(),
                from_device,
            });
        }

        // |Frontier| >= 2 -> 真多机分叉冲突！
        let local_id = local_tip
            .map(ToString::to_string)
            .unwrap_or_else(|| frontier[0].clone());
        let remote_frontier_refs: Vec<RemoteBranchRef> = other_device_refs
            .into_iter()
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

    /// 收集从 `tip` 往上直到遇到已存在于 `stop_set` 的全部本地提交（优先走 SQLite 桥接后的父链）
    pub(super) fn collect_unpushed_chain(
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
            let (p1, p2) = self.vault.get_snapshot_parents(&curr)?;
            if let Some(p1) = p1 {
                if !stop_set.contains(&p1) && self.vault.has_snapshot(&p1)? {
                    queue.push_back(p1);
                }
            }
            if let Some(p2) = p2 {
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
