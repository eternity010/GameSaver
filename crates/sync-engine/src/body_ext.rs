use gamesaver_rule_engine::{
    strip_prefix_ci, FileScopePolicy, PathVar, RuleEngineError, ScopeRule,
};
use gamesaver_save_vault::Vault;
use std::path::Path;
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
        let install_root = self.vault.get_game(game_id).ok().map(|g| g.install_root);
        let mut exclusions = Vec::new();
        let game_root_prefix = PathVar::GameRoot.placeholder();
        for scope in rule.scopes {
            if let ScopeRule::File(f) = scope {
                let Some(clean_dir) = resolve_rel_under_game_root(
                    &f.root,
                    game_root_prefix,
                    install_root.as_deref(),
                ) else {
                    continue;
                };
                match f.policy {
                    FileScopePolicy::WholeSubtree => {
                        if clean_dir.is_empty() {
                            for inc in f.include {
                                let p = inc.trim().replace('\\', "/");
                                let p = p.trim_start_matches('/');
                                if !p.is_empty() {
                                    exclusions.push(p.to_string());
                                }
                            }
                        } else {
                            exclusions.push(format!("{clean_dir}/**"));
                        }
                    }
                    FileScopePolicy::IncludeGlobs | FileScopePolicy::ExplicitFiles => {
                        for inc in f.include {
                            let p = inc.trim().replace('\\', "/");
                            let p = p.trim_start_matches('/');
                            if p.is_empty() {
                                continue;
                            }
                            if clean_dir.is_empty() {
                                exclusions.push(p.to_string());
                            } else {
                                exclusions.push(format!("{clean_dir}/{p}"));
                            }
                        }
                    }
                }
            }
        }
        exclusions.sort();
        exclusions.dedup();
        Ok(exclusions)
    }
}

fn resolve_rel_under_game_root(
    raw_root: &str,
    game_root_prefix: &str,
    install_root: Option<&Path>,
) -> Option<String> {
    let norm = raw_root.trim().replace('\\', "/");
    if norm.is_empty() {
        return None;
    }
    if norm == game_root_prefix || norm == "<base>" {
        return Some(String::new());
    }
    if let Some(rel) = norm
        .strip_prefix(&format!("{game_root_prefix}/"))
        .or_else(|| norm.strip_prefix("<base>/"))
    {
        return Some(rel.trim_matches('/').to_string());
    }
    // 其它路径变量（如 <winAppData> / <winDocuments>）不在游戏本体目录内
    if norm.starts_with('<') {
        return None;
    }
    // 绝对路径（盘符或 UNC）：若落在 install_root 内则提取相对子路径
    let is_abs = norm.starts_with('/')
        || (norm.len() >= 2 && norm.as_bytes()[1] == b':');
    if is_abs {
        let base = install_root?;
        let rel = strip_prefix_ci(Path::new(&norm), base)?;
        return Some(
            rel.to_string_lossy()
                .replace('\\', "/")
                .trim_matches('/')
                .to_string(),
        );
    }
    // 裸相对路径（如 `GameSave`、`./www/save`）直接相对 `<gameRoot>`
    let clean = norm
        .trim_start_matches("./")
        .trim_matches('/');
    if clean.contains("..") {
        return None;
    }
    Some(clean.to_string())
}
