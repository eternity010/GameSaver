use gamesaver_rule_engine::{PathVar, RuleEngineError, ScopeRule};
use gamesaver_save_vault::Vault;
use std::sync::Arc;

/// Phase 3 预留给独立可选模块 `body-archive-ext` 的单向只读协作接口：
/// 打包便携游戏本体时自动剔除 `<gameRoot>` 下全部受保护存档范围，保证云端本体包纯净。
pub trait BodyExclusionProvider: Send + Sync {
    fn protected_relative_exclusions(&self, game_id: &str) -> Result<Vec<String>, RuleEngineError>;
}

pub struct VaultBodyExclusionProvider {
    vault: Arc<Vault>,
}

impl VaultBodyExclusionProvider {
    pub fn new(vault: Arc<Vault>) -> Self {
        Self { vault }
    }
}

impl BodyExclusionProvider for VaultBodyExclusionProvider {
    fn protected_relative_exclusions(&self, game_id: &str) -> Result<Vec<String>, RuleEngineError> {
        let Ok(rule) = self.vault.get_active_rule(game_id) else {
            return Ok(Vec::new());
        };
        let mut exclusions = Vec::new();
        let prefix = PathVar::GameRoot.placeholder();
        for scope in rule.scopes {
            if let ScopeRule::File(f) = scope {
                let norm = f.root.trim().replace('\\', "/");
                if norm == prefix {
                    for inc in f.include {
                        exclusions.push(inc.trim_start_matches('/').to_string());
                    }
                } else if let Some(rel_dir) = norm.strip_prefix(&format!("{prefix}/")) {
                    let clean_dir = rel_dir.trim_matches('/');
                    if !clean_dir.is_empty() {
                        exclusions.push(format!("{clean_dir}/**"));
                    }
                }
            }
        }
        exclusions.sort();
        exclusions.dedup();
        Ok(exclusions)
    }
}
