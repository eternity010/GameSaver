use super::{
    now_unix, parse_platform_source, sanitize_slug, BootstrapGameTarget, BootstrapOptions,
    BootstrapReport, RemoteCatalogDeviceDoc, RemoteCatalogGameEntry, SyncCoordinator,
    SyncExecutionOutcome, REPO_PREFIX,
};
use crate::error::SyncError;
use gamesaver_rule_engine::SaveRuleDocument;
use gamesaver_save_vault::RegisterGameRequest;
use std::collections::HashMap;
use std::path::PathBuf;

impl SyncCoordinator {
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
}
