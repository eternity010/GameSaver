use crate::model::{FileScopePolicy, FileScopeRule};
use crate::path_vars::strip_prefix_ci;
use globset::{Glob, GlobSet, GlobSetBuilder};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScopePathMatch {
    /// 路径不在此 FileScopeRule 的根目录下
    Outside,
    /// 路径在根目录下，但被 `exclude` 排除或不符合 `include`/`ExplicitFiles`
    Excluded,
    /// 路径在根目录下且命中受保护范围（纳入快照、热备防抖、锁探针与防撕裂检查）
    Included,
}

/// 单一真相源的 `FileScopeRule` 路径匹配器：供 `save-vault` 快照扫描与 `session-runtime` ETW 热备防抖共用，
/// 确保日志/缓存等被 `exclude` 排除的文件既不会进入快照，也不会误触发局内热备、锁探针或防撕裂误报。
#[derive(Debug, Clone)]
pub struct CompiledFileScopeMatcher {
    canonical_root: PathBuf,
    policy: FileScopePolicy,
    explicit_files_lower: Vec<String>,
    include_set: Option<GlobSet>,
    exclude_set: Option<GlobSet>,
    max_walk_depth: Option<usize>,
}

impl CompiledFileScopeMatcher {
    pub fn new(canonical_root: PathBuf, rule: &FileScopeRule) -> Self {
        let exclude_set = compile_ci_globset(&rule.exclude);
        let (explicit_files_lower, include_set, max_walk_depth) = match rule.policy {
            FileScopePolicy::ExplicitFiles => {
                let files: Vec<String> = rule
                    .include
                    .iter()
                    .map(|raw| normalize_rel_path(raw))
                    .filter(|rel| !rel.is_empty() && !has_parent_dir_segment(rel))
                    .map(|rel| rel.to_ascii_lowercase())
                    .collect();
                let depth = files
                    .iter()
                    .map(|p| p.split('/').count())
                    .max()
                    .unwrap_or(1);
                (files, None, Some(depth))
            }
            FileScopePolicy::IncludeGlobs => {
                let all_top_level = !rule.include.is_empty()
                    && rule.include.iter().all(|p| {
                        let norm = p.trim().replace('\\', "/");
                        !norm.contains('/') && !norm.contains("**")
                    });
                (
                    Vec::new(),
                    compile_ci_globset(&rule.include),
                    if all_top_level { Some(1) } else { None },
                )
            }
            FileScopePolicy::WholeSubtree => (Vec::new(), None, None),
        };

        Self {
            canonical_root,
            policy: rule.policy,
            explicit_files_lower,
            include_set,
            exclude_set,
            max_walk_depth,
        }
    }

    pub fn canonical_root(&self) -> &Path {
        &self.canonical_root
    }

    /// 当规则仅匹配根目录直属通配符（如 `*.sav`）或固定深度显式文件时，返回最大遍历深度，避免全盘递归整个游戏资源树。
    pub fn max_walk_depth(&self) -> Option<usize> {
        self.max_walk_depth
    }

    /// 校验相对于 `canonical_root` 的路径（`/` 分隔）是否受此规则保护。
    pub fn matches_rel_path(&self, rel_path: &str) -> bool {
        let rel = normalize_rel_path(rel_path);
        if rel.is_empty() || has_parent_dir_segment(&rel) {
            return false;
        }
        let rel_lower = rel.to_ascii_lowercase();
        if self
            .exclude_set
            .as_ref()
            .map(|g| g.is_match(&rel_lower))
            .unwrap_or(false)
        {
            return false;
        }
        match self.policy {
            FileScopePolicy::ExplicitFiles => self.explicit_files_lower.iter().any(|p| p == &rel_lower),
            FileScopePolicy::IncludeGlobs => self
                .include_set
                .as_ref()
                .map(|g| g.is_match(&rel_lower))
                .unwrap_or(false),
            FileScopePolicy::WholeSubtree => true,
        }
    }

    /// 对任意绝对文件路径判定其相对该规则的归属状态（`Outside` / `Excluded` / `Included`）。
    pub fn classify_abs_path(&self, abs_path: &Path) -> ScopePathMatch {
        let Some(rel_path) = strip_prefix_ci(abs_path, &self.canonical_root) else {
            return ScopePathMatch::Outside;
        };
        let rel = rel_path.to_string_lossy();
        if self.matches_rel_path(&rel) {
            ScopePathMatch::Included
        } else {
            ScopePathMatch::Excluded
        }
    }
}

pub fn compile_ci_globset(patterns: &[String]) -> Option<GlobSet> {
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

fn has_parent_dir_segment(rel: &str) -> bool {
    rel.split('/').any(|seg| seg == "..")
}

fn normalize_rel_path(raw: &str) -> String {
    raw.trim()
        .replace('\\', "/")
        .trim_start_matches("./")
        .trim_start_matches('/')
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::{EnginePluginRegistry, PluginScopeTemplate};

    #[test]
    fn unity_builtin_excludes_text_logs_and_autocloud_without_harming_legit_txt_saves() {
        let reg = EnginePluginRegistry::load_builtins().unwrap();
        let unity = reg
            .plugins()
            .iter()
            .find(|p| p.id == "engine-unity")
            .expect("unity builtin plugin");
        let PluginScopeTemplate::File {
            policy,
            include,
            exclude,
            ..
        } = &unity.candidate_scopes[0]
        else {
            panic!("expected file scope");
        };

        let rule = FileScopeRule {
            id: "unity-locallow".into(),
            root: "<winLocalAppDataLow>/Questing Goose Studio/Probably Stolen".into(),
            policy: *policy,
            include: include.clone(),
            exclude: exclude.clone(),
            max_file_bytes: 64 * 1024 * 1024,
            max_file_count: 2000,
        };
        let root = PathBuf::from(r"C:\Users\Player\AppData\LocalLow\Questing Goose Studio\Probably Stolen");
        let matcher = CompiledFileScopeMatcher::new(root.clone(), &rule);

        // 噪音日志/分析/Steam 标记：必须全部判定为 Excluded
        for noisy in [
            "Player.log",
            "Player-prev.log",
            "mod-audit.log",
            "GameLog_2026-12-21_10-12-21.txt",
            "output_log.txt",
            "log_2026.txt",
            "debug_dump.txt",
            "crash_report.txt",
            "steam_autocloud.vdf",
            r"Log\log.txt",
            r"NaninovelLogs\NaninovelExecutionLog_2026-11-22_13-32-20.txt",
            r"Unity\fda3e04d\Analytics\ArchivedEvents\123.bin",
        ] {
            assert_eq!(
                matcher.classify_abs_path(&root.join(noisy)),
                ScopePathMatch::Excluded,
                "noisy file `{noisy}` must be Excluded"
            );
        }

        // 真实存档、Mod 配置以及含 "log" 字根的合法业务文件名（dialog/catalog/prologue）：必须全部 Included
        for legit in [
            "save_1.es3",
            "saves_index.es3",
            "SaveFile.es3",
            "dialog.txt",
            "catalog.txt",
            "prologue.txt",
            r"ModConfigs\smart_inventory_arrange.json",
            r"ModData\smart_inventory_arrange\settings-intro-seen.txt",
        ] {
            assert_eq!(
                matcher.classify_abs_path(&root.join(legit)),
                ScopePathMatch::Included,
                "legitimate save/config `{legit}` must remain Included"
            );
        }

        assert_eq!(
            matcher.classify_abs_path(Path::new(r"C:\Users\Player\Documents\OtherGame\slot.sav")),
            ScopePathMatch::Outside
        );
    }
}
