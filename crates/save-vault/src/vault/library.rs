use super::{
    now_unix, row_to_game, rule_source_str, GameRecord, InstalledBodyMeta, RegisterGameRequest,
    RuleSuggestionRecord, Vault,
};
use crate::error::VaultError;
use gamesaver_rule_engine::SaveRuleDocument;
use rusqlite::{params, OptionalExtension};
use std::path::Path;
use uuid::Uuid;

impl Vault {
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

    /// 一次性查询全部游戏最近一次快照的时间戳（用于「最近活跃」排序，避免改名/重装干扰顺序）
    pub fn latest_snapshot_timestamps(
        &self,
    ) -> Result<std::collections::HashMap<String, i64>, VaultError> {
        let conn = self.conn.lock().unwrap();
        let mut stmt =
            conn.prepare("SELECT game_id, MAX(created_at) FROM snapshots GROUP BY game_id")?;
        let mut out = std::collections::HashMap::new();
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
        for row in rows {
            let (gid, ts) = row?;
            out.insert(gid, ts);
        }
        Ok(out)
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

    pub fn get_installed_body_meta(
        &self,
        game_id: &str,
    ) -> Result<Option<InstalledBodyMeta>, VaultError> {
        let conn = self.conn.lock().unwrap();
        let raw: Option<String> = conn
            .query_row(
                "SELECT body_module_json FROM games WHERE game_id = ?1",
                params![game_id],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        Ok(raw.and_then(|json| serde_json::from_str::<InstalledBodyMeta>(&json).ok()))
    }

    pub fn set_installed_body_meta(
        &self,
        game_id: &str,
        meta: Option<&InstalledBodyMeta>,
    ) -> Result<(), VaultError> {
        let json_opt = match meta {
            Some(m) => Some(
                serde_json::to_string(m)
                    .map_err(|e| VaultError::Io(std::io::Error::other(e.to_string())))?,
            ),
            None => None,
        };
        let conn = self.conn.lock().unwrap();
        let affected = conn.execute(
            "UPDATE games SET body_module_json = ?1 WHERE game_id = ?2",
            params![json_opt, game_id],
        )?;
        if affected == 0 {
            return Err(VaultError::GameNotFound(game_id.to_string()));
        }
        Ok(())
    }

    pub fn update_game_managed_location(
        &self,
        game_id: &str,
        new_root: &Path,
        platform_source: &str,
    ) -> Result<GameRecord, VaultError> {
        self.update_game_managed_install(game_id, new_root, None, platform_source)
    }

    pub fn update_game_managed_install(
        &self,
        game_id: &str,
        new_root: &Path,
        executable_rel: Option<&Path>,
        platform_source: &str,
    ) -> Result<GameRecord, VaultError> {
        let now = now_unix();
        {
            let conn = self.conn.lock().unwrap();
            let affected = match executable_rel.filter(|p| !p.as_os_str().is_empty()) {
                Some(exe_rel) => conn.execute(
                    "UPDATE games SET install_root = ?1, executable_rel = ?2, platform_source = ?3, updated_at = ?4 WHERE game_id = ?5",
                    params![
                        new_root.to_string_lossy().as_ref(),
                        exe_rel.to_string_lossy().as_ref(),
                        platform_source,
                        now,
                        game_id
                    ],
                )?,
                None => conn.execute(
                    "UPDATE games SET install_root = ?1, platform_source = ?2, updated_at = ?3 WHERE game_id = ?4",
                    params![
                        new_root.to_string_lossy().as_ref(),
                        platform_source,
                        now,
                        game_id
                    ],
                )?,
            };
            if affected == 0 {
                return Err(VaultError::GameNotFound(game_id.to_string()));
            }
        }
        self.get_game(game_id)
    }

    pub fn rename_game(
        &self,
        game_id: &str,
        display_name: &str,
    ) -> Result<GameRecord, VaultError> {
        let trimmed = display_name.trim();
        let now = now_unix();
        {
            let conn = self.conn.lock().unwrap();
            let affected = conn.execute(
                "UPDATE games SET display_name = ?1, updated_at = ?2 WHERE game_id = ?3",
                params![trimmed, now, game_id],
            )?;
            if affected == 0 {
                return Err(VaultError::GameNotFound(game_id.to_string()));
            }
        }
        self.get_game(game_id)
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

}
