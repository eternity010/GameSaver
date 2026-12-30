use super::{
    now_unix, parse_platform_source, sanitize_slug, BootstrapGameTarget, BootstrapOptions,
    BootstrapReport, ImportCatalogGameReport, MergedRemoteCatalogGame, RemoteCatalogDeviceDoc,
    RemoteCatalogGameEntry, SyncCoordinator, SyncExecutionOutcome, REPO_PREFIX,
};
use crate::error::SyncError;
use gamesaver_rule_engine::SaveRuleDocument;
use gamesaver_save_vault::RegisterGameRequest;
use std::collections::HashMap;
use std::path::PathBuf;

impl SyncCoordinator {
    /// 将本机全部游戏清单与已确认的跨机可移植存档规则（`rule_yaml`）发布到云端 `catalog/device__<id>.json`
    pub async fn publish_device_catalog(&self) -> Result<usize, SyncError> {
        let games = self.vault.list_games()?;
        let mut entries = Vec::with_capacity(games.len());
        for g in games {
            let active_rule = self.vault.get_active_rule(&g.game_id).ok();
            let rule_source = active_rule.as_ref().and_then(|r| {
                serde_json::to_value(r.source)
                    .ok()
                    .and_then(|v| v.as_str().map(ToString::to_string))
            });
            let rule_yaml = active_rule
                .as_ref()
                .and_then(|r| serde_yaml::to_string(r).ok());
            entries.push(RemoteCatalogGameEntry {
                game_id: g.game_id,
                display_name: g.display_name,
                executable_rel: g.executable_rel.to_string_lossy().replace('\\', "/"),
                platform_source: g.platform_source,
                platform_app_id: g.platform_app_id,
                active_branch: g.active_branch,
                rule_yaml,
                rule_source,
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

    /// 读取并合并云端所有设备发布的跨机游戏目录与已识别规则（同 `game_id` 优先保留最新且含规则的版本）
    pub async fn list_remote_catalog(&self) -> Result<Vec<MergedRemoteCatalogGame>, SyncError> {
        let catalog_dir = format!("{REPO_PREFIX}/catalog");
        let files = match self.storage.list(&catalog_dir).await {
            Ok(list) => list,
            Err(SyncError::NotFound(_)) => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };

        let mut merged: HashMap<String, MergedRemoteCatalogGame> = HashMap::new();
        for entry in files {
            if entry.is_dir || !entry.path.ends_with(".json") {
                continue;
            }
            let wire = self.storage.read(&entry.path).await?;
            let plain = self.codec.decode(&entry.path, &wire)?;
            let doc: RemoteCatalogDeviceDoc =
                serde_json::from_slice(&plain).map_err(|e| SyncError::Codec(e.to_string()))?;
            self.vault
                .record_device_name(&doc.device_id, &doc.device_name);
            for g in doc.games {
                let candidate = MergedRemoteCatalogGame {
                    has_rule: g.rule_yaml.is_some(),
                    game_id: g.game_id.clone(),
                    display_name: g.display_name,
                    executable_rel: g.executable_rel,
                    platform_source: g.platform_source,
                    platform_app_id: g.platform_app_id,
                    active_branch: g.active_branch,
                    rule_source: g.rule_source,
                    rule_yaml: g.rule_yaml,
                    from_device_name: doc.device_name.clone(),
                    updated_at: doc.updated_at,
                };
                match merged.get_mut(&g.game_id) {
                    None => {
                        merged.insert(g.game_id, candidate);
                    }
                    Some(prev) => {
                        if candidate.updated_at > prev.updated_at {
                            // 绝不用更新但无规则的设备记录覆盖掉已有规则！
                            let mut next = candidate;
                            if !next.has_rule && prev.has_rule {
                                next.has_rule = true;
                                next.rule_yaml = prev.rule_yaml.clone();
                                next.rule_source = prev.rule_source.clone();
                            }
                            *prev = next;
                        } else if !prev.has_rule && candidate.has_rule {
                            prev.has_rule = true;
                            prev.rule_yaml = candidate.rule_yaml;
                            prev.rule_source = candidate.rule_source;
                        }
                    }
                }
            }
        }

        let mut out: Vec<MergedRemoteCatalogGame> = merged.into_values().collect();
        out.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then(a.display_name.cmp(&b.display_name))
        });
        Ok(out)
    }

    /// 单游戏跨机绑定与导入：
    /// - 本机未注册时：沿用云端 `game_id` 绑定到本机安装目录与启动文件，实现异名/换盘符无缝接管；
    /// - 导入云端跨机可移植 `rule_yaml`（冷门游戏免二次学习）；
    /// - 可选立即拉取云端最新存档并恢复到本机工作区。
    pub async fn import_remote_catalog_game(
        &self,
        remote_game: &MergedRemoteCatalogGame,
        local_game_id_override: Option<&str>,
        local_install_root: Option<PathBuf>,
        local_executable_rel: Option<PathBuf>,
        apply_rule: bool,
        restore_saves: bool,
    ) -> Result<ImportCatalogGameReport, SyncError> {
        let target_game_id = local_game_id_override
            .unwrap_or(&remote_game.game_id)
            .to_string();
        let existing = self.vault.get_game(&target_game_id).ok();
        let mut registered_new = false;

        if existing.is_none() {
            let install_root = local_install_root.ok_or_else(|| {
                SyncError::InvalidConflictState(format!(
                    "游戏 `{}` 尚未在本机注册，请先指定本机安装目录或启动文件",
                    remote_game.display_name
                ))
            })?;
            let executable_rel =
                local_executable_rel.unwrap_or_else(|| PathBuf::from(&remote_game.executable_rel));
            let platform_source = parse_platform_source(&remote_game.platform_source);
            self.vault.register_game(RegisterGameRequest {
                game_id: target_game_id.clone(),
                display_name: remote_game.display_name.clone(),
                install_root,
                executable_rel,
                platform_source,
                platform_app_id: remote_game.platform_app_id.clone(),
            })?;
            registered_new = true;
        } else if let Some(new_root) = local_install_root {
            let existing_src = existing
                .as_ref()
                .map(|g| g.platform_source.as_str())
                .unwrap_or("local");
            let _ = self.vault.update_game_managed_install(
                &target_game_id,
                &new_root,
                local_executable_rel.as_deref(),
                existing_src,
            );
        }

        let mut rule_applied = false;
        if apply_rule {
            if let Some(yaml) = &remote_game.rule_yaml {
                let mut doc: SaveRuleDocument =
                    serde_yaml::from_str(yaml).map_err(|e| SyncError::Codec(e.to_string()))?;
                doc.game_id = target_game_id.clone();
                self.vault.set_active_rule(&target_game_id, doc)?;
                rule_applied = true;
            }
        }

        let mut saves_restored = false;
        let mut sync_outcome = None;
        if restore_saves && target_game_id == remote_game.game_id {
            let rep = self
                .sync_game_auto(&target_game_id, &remote_game.active_branch)
                .await?;
            match &rep.outcome {
                SyncExecutionOutcome::PulledFastForward {
                    workspace_updated: true,
                    ..
                } => {
                    saves_restored = true;
                }
                SyncExecutionOutcome::PulledFastForward {
                    workspace_updated: false,
                    ..
                } if registered_new
                    && remote_game.active_branch != "main"
                    && self
                        .vault
                        .switch_branch(&target_game_id, &remote_game.active_branch)
                        .is_ok() =>
                {
                    // 新机导入且远端活跃分支非 main：同步拉取后显式切换并恢复到该活跃分支
                    saves_restored = true;
                }
                _ => {}
            }
            sync_outcome = Some(rep.outcome);
        }

        Ok(ImportCatalogGameReport {
            game_id: target_game_id,
            registered_new,
            rule_applied,
            saves_restored,
            sync_outcome,
        })
    }

    /// 新机器冷启动导入：读取远端所有设备目录，为已匹配本机路径的游戏注册实体、导入规则、写入 `<steamId>` 映射并拉取最新存档
    pub async fn bootstrap_new_machine(
        &self,
        opts: BootstrapOptions,
    ) -> Result<BootstrapReport, SyncError> {
        let merged_list = self.list_remote_catalog().await?;
        let discovered_remote_games = merged_list.len();
        let targets_by_id: HashMap<&str, &BootstrapGameTarget> = opts
            .local_targets
            .iter()
            .map(|t| (t.game_id.as_str(), t))
            .collect();

        let mut registered_games = Vec::new();
        let mut restored_games = Vec::new();

        for remote_game in &merged_list {
            let Some(target) = targets_by_id.get(remote_game.game_id.as_str()) else {
                continue;
            };
            let rep = self
                .import_remote_catalog_game(
                    remote_game,
                    None,
                    Some(target.local_install_root.clone()),
                    None,
                    true,
                    false,
                )
                .await?;
            if let Some(sid) = &target.steam_id_override {
                self.vault
                    .set_steam_id_override(&rep.game_id, Some(sid.as_str()))?;
            }
            registered_games.push(rep.game_id.clone());

            if opts.restore_saves {
                let sync_rep = self
                    .sync_game_auto(&rep.game_id, &remote_game.active_branch)
                    .await?;
                let restored = match sync_rep.outcome {
                    SyncExecutionOutcome::PulledFastForward {
                        workspace_updated: true,
                        ..
                    } => true,
                    SyncExecutionOutcome::PulledFastForward {
                        workspace_updated: false,
                        ..
                    } if rep.registered_new && remote_game.active_branch != "main" => self
                        .vault
                        .switch_branch(&rep.game_id, &remote_game.active_branch)
                        .is_ok(),
                    _ => false,
                };
                if restored {
                    restored_games.push(rep.game_id);
                }
            }
        }

        registered_games.sort();
        restored_games.sort();
        Ok(BootstrapReport {
            discovered_remote_games,
            registered_games,
            restored_games,
        })
    }
}
