mod extractors;

pub use extractors::parse_unity_company_product;

use crate::error::RuleEngineError;
use crate::matcher::{CompiledFileScopeMatcher, ScopePathMatch};
use crate::model::{
    FileScopePolicy, FileScopeRule, RegistryScopeRule, RuleSource, SaveRuleDocument, ScopeRule,
    DEFAULT_MAX_FILE_BYTES, DEFAULT_MAX_FILE_COUNT, RULE_SCHEMA_VERSION,
};
use crate::path_vars::PathResolver;
use crate::portable_saves::merge_unique_scopes;
use extractors::{run_extractors, substitute_vars};
use globset::{Glob, GlobSet, GlobSetBuilder};
use serde::Deserialize;
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use walkdir::WalkDir;

const MAX_SCAN_DEPTH: usize = 6;
const MAX_SCAN_ENTRIES: usize = 4_000;
const MAX_POPULATED_CHECK_FILES: usize = 256;

const BUILTIN_ENGINE_YAMLS: &[(&str, &str)] = &[
    ("unity.yaml", include_str!("../../../../rules/engines/unity.yaml")),
    ("unreal.yaml", include_str!("../../../../rules/engines/unreal.yaml")),
    ("rpgm-mz.yaml", include_str!("../../../../rules/engines/rpgm-mz.yaml")),
    ("rpgm-mv.yaml", include_str!("../../../../rules/engines/rpgm-mv.yaml")),
    ("renpy.yaml", include_str!("../../../../rules/engines/renpy.yaml")),
    ("godot.yaml", include_str!("../../../../rules/engines/godot.yaml")),
    ("gamemaker.yaml", include_str!("../../../../rules/engines/gamemaker.yaml")),
    ("kirikiri.yaml", include_str!("../../../../rules/engines/kirikiri.yaml")),
    ("nwjs-electron.yaml", include_str!("../../../../rules/engines/nwjs-electron.yaml")),
    ("emu-goldberg.yaml", include_str!("../../../../rules/engines/emu-goldberg.yaml")),
    ("emu-rune-codex.yaml", include_str!("../../../../rules/engines/emu-rune-codex.yaml")),
];

#[derive(Debug, Clone, Deserialize)]
pub struct EnginePluginSpec {
    pub id: String,
    pub display_name: String,
    pub priority: u16,
    #[serde(default)]
    pub direct_activate_if_exists: bool,
    pub detect: DetectCondition,
    #[serde(default)]
    pub extractors: Vec<ExtractorSpec>,
    pub candidate_scopes: Vec<PluginScopeTemplate>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct DetectCondition {
    #[serde(default)]
    pub any_glob: Vec<String>,
    #[serde(default)]
    pub all_glob: Vec<String>,
    #[serde(default)]
    pub none_glob: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ExtractorSpec {
    UnityGlobalGameManagers {
        source_glob: String,
        company_var: String,
        product_var: String,
    },
    GodotProjectConfig {
        source_glob: String,
        name_var: String,
        custom_dir_var: String,
    },
    IniKey {
        source_glob: String,
        #[serde(default)]
        section: Option<String>,
        key: String,
        output: String,
    },
    JsonPointer {
        source_glob: String,
        pointer: String,
        output: String,
    },
    TextTrim {
        source_glob: String,
        output: String,
    },
    RegexFile {
        source_glob: String,
        pattern: String,
        group: usize,
        output: String,
    },
    PeVersionInfo {
        #[serde(default)]
        company_var: Option<String>,
        #[serde(default)]
        product_var: Option<String>,
    },
    DirName {
        output: String,
    },
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PluginScopeTemplate {
    File {
        id: String,
        root: String,
        policy: FileScopePolicy,
        #[serde(default)]
        include: Vec<String>,
        #[serde(default)]
        exclude: Vec<String>,
    },
    Registry {
        id: String,
        root: String,
        #[serde(default)]
        include_values: Vec<String>,
        #[serde(default)]
        exclude_values: Vec<String>,
        #[serde(default)]
        exclude_subkeys: Vec<String>,
    },
}

#[derive(Debug, Clone)]
pub struct PluginMatchResult {
    pub plugin_id: String,
    pub display_name: String,
    pub confidence: u8,
    pub direct_activate: bool,
    pub rule: SaveRuleDocument,
    pub hint_roots: Vec<String>,
    pub explanation: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum MatchQuality {
    FallbackOnly = 0,
    ExistingDir = 1,
    PopulatedSaveDir = 2,
}

struct EvaluatedPluginMatch {
    quality: MatchQuality,
    result: PluginMatchResult,
    populated_file_scopes: Vec<ScopeRule>,
}

#[derive(Debug, Clone)]
pub struct EnginePluginRegistry {
    plugins: Vec<EnginePluginSpec>,
}

impl EnginePluginRegistry {
    pub fn load_builtins() -> Result<Self, RuleEngineError> {
        let mut plugins = Vec::with_capacity(BUILTIN_ENGINE_YAMLS.len());
        for (name, yaml) in BUILTIN_ENGINE_YAMLS {
            let spec: EnginePluginSpec =
                serde_yaml::from_str(yaml).map_err(|e| RuleEngineError::InvalidPlugin {
                    plugin_id: (*name).to_string(),
                    reason: e.to_string(),
                })?;
            plugins.push(spec);
        }
        plugins.sort_by(|a, b| b.priority.cmp(&a.priority).then(a.id.cmp(&b.id)));
        Ok(Self { plugins })
    }

    /// 加载外部覆盖目录中的 `.yaml` / `.yml` 插件（同 `id` 覆盖内置规则，便于免发版热更新）
    pub fn load_with_override_dir(override_dir: Option<&Path>) -> Result<Self, RuleEngineError> {
        let mut reg = Self::load_builtins()?;
        if let Some(dir) = override_dir.filter(|d| d.is_dir()) {
            let mut by_id: HashMap<String, EnginePluginSpec> = reg
                .plugins
                .into_iter()
                .map(|p| (p.id.clone(), p))
                .collect();
            for entry in fs::read_dir(dir)?.flatten() {
                let path = entry.path();
                let is_yaml = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|e| e.eq_ignore_ascii_case("yaml") || e.eq_ignore_ascii_case("yml"))
                    .unwrap_or(false);
                if !is_yaml {
                    continue;
                }
                let raw = fs::read_to_string(&path)?;
                let spec: EnginePluginSpec =
                    serde_yaml::from_str(&raw).map_err(|e| RuleEngineError::InvalidPlugin {
                        plugin_id: path.display().to_string(),
                        reason: e.to_string(),
                    })?;
                by_id.insert(spec.id.clone(), spec);
            }
            let mut merged: Vec<_> = by_id.into_values().collect();
            merged.sort_by(|a, b| b.priority.cmp(&a.priority).then(a.id.cmp(&b.id)));
            reg.plugins = merged;
        }
        Ok(reg)
    }

    pub fn plugins(&self) -> &[EnginePluginSpec] {
        &self.plugins
    }

    /// 扫描目标游戏目录，评估全部匹配的 YAML 插件并择优合并：
    /// 1. 优先选择本机真实存在且含有效存档文件（非纯日志/空目录）的插件；
    /// 2. 其次选择本机已存在对应目录的插件；最后才回退到尚未建目录的模板规则；
    /// 3. 若多个插件（如 Steam 模拟层 + 引擎目录）均命中了含真实存档文件的目录，自动合并双边范围避免漏存。
    pub fn match_directory(
        &self,
        game_id: &str,
        install_root: &Path,
        executable_rel: &Path,
        resolver: &dyn PathResolver,
    ) -> Result<Option<PluginMatchResult>, RuleEngineError> {
        let rel_files = collect_bounded_rel_files(install_root);
        let exe_abs = install_root.join(executable_rel);
        let mut evaluated = Vec::new();

        for plugin in &self.plugins {
            if !matches_detect(&plugin.detect, &rel_files) {
                continue;
            }
            if let Some(m) =
                evaluate_plugin(plugin, game_id, install_root, &exe_abs, &rel_files, resolver)
            {
                evaluated.push(m);
            }
        }

        if evaluated.is_empty() {
            return Ok(None);
        }

        // plugins 已按 priority 降序排列；选取 quality 最高（同 quality 取 priority 最高）的主命中
        let best_idx = evaluated
            .iter()
            .enumerate()
            .max_by(|(idx_a, a), (idx_b, b)| {
                a.quality
                    .cmp(&b.quality)
                    .then_with(|| idx_b.cmp(idx_a))
            })
            .map(|(idx, _)| idx)
            .unwrap_or(0);

        let mut primary = evaluated.remove(best_idx);

        // 若主命中及其他次级插件均检出含真实非噪声文件的存档目录，自动并入次级真实文件范围（绝不并入纯日志目录）
        if primary.quality == MatchQuality::PopulatedSaveDir {
            for secondary in evaluated {
                if secondary.quality != MatchQuality::PopulatedSaveDir {
                    continue;
                }
                let added =
                    merge_unique_scopes(&mut primary.result.rule, secondary.populated_file_scopes);
                if !added.is_empty() {
                    let note = format!(
                        "同时纳入 {} 真实存档目录：{}",
                        secondary.result.display_name,
                        added.join(", ")
                    );
                    primary.result.rule.notes.push(note.clone());
                    primary.result.explanation.push_str(&format!("；{note}"));
                    primary.result.hint_roots.extend(added);
                }
            }
        }

        Ok(Some(primary.result))
    }
}

fn evaluate_plugin(
    plugin: &EnginePluginSpec,
    game_id: &str,
    install_root: &Path,
    exe_abs: &Path,
    rel_files: &[String],
    resolver: &dyn PathResolver,
) -> Option<EvaluatedPluginMatch> {
    let vars = run_extractors(&plugin.extractors, install_root, exe_abs, rel_files);

    let mut populated_file_scopes = Vec::new();
    let mut existing_scopes = Vec::new();
    let mut fallback_scopes = Vec::new();
    let mut hint_roots = Vec::new();

    for tpl in &plugin.candidate_scopes {
        match tpl {
            PluginScopeTemplate::File {
                id,
                root,
                policy,
                include,
                exclude,
            } => {
                let Some(expanded_root) = substitute_vars(root, &vars) else {
                    continue;
                };
                hint_roots.push(expanded_root.clone());
                let file_rule = FileScopeRule {
                    id: id.clone(),
                    root: expanded_root.clone(),
                    policy: *policy,
                    include: include.clone(),
                    exclude: exclude.clone(),
                    max_file_bytes: DEFAULT_MAX_FILE_BYTES,
                    max_file_count: DEFAULT_MAX_FILE_COUNT,
                };
                let resolved = resolver
                    .resolve_file_template(&expanded_root, install_root, None)
                    .ok();
                let exists = resolved
                    .as_ref()
                    .map(|r| r.canonical_root.exists())
                    .unwrap_or(false);
                let scope = ScopeRule::File(file_rule.clone());
                if exists {
                    if let Some(res) = resolved.as_ref() {
                        if dir_has_matching_save_files(&res.canonical_root, &file_rule) {
                            populated_file_scopes.push(scope.clone());
                        }
                    }
                    existing_scopes.push(scope);
                } else {
                    fallback_scopes.push(scope);
                }
            }
            PluginScopeTemplate::Registry {
                id,
                root,
                include_values,
                exclude_values,
                exclude_subkeys,
            } => {
                let Some(expanded_root) = substitute_vars(root, &vars) else {
                    continue;
                };
                if resolver.resolve_registry_template(&expanded_root).is_err() {
                    continue;
                }
                let scope = ScopeRule::Registry(RegistryScopeRule {
                    id: id.clone(),
                    root: expanded_root,
                    include_values: include_values.clone(),
                    exclude_values: exclude_values.clone(),
                    exclude_subkeys: exclude_subkeys.clone(),
                });
                existing_scopes.push(scope);
            }
        }
    }

    let has_populated = !populated_file_scopes.is_empty();
    let has_existing_file_scope = existing_scopes
        .iter()
        .any(|s| matches!(s, ScopeRule::File(_)));

    let (quality, chosen_scopes, confidence, direct_activate, explanation) = if has_populated {
        (
            MatchQuality::PopulatedSaveDir,
            existing_scopes,
            90,
            plugin.direct_activate_if_exists,
            format!(
                "L1 命中 {} 插件且已验证真实存档文件",
                plugin.display_name
            ),
        )
    } else if has_existing_file_scope {
        (
            MatchQuality::ExistingDir,
            existing_scopes,
            88,
            plugin.direct_activate_if_exists,
            format!(
                "L1 命中 {} 插件且本机已定位到存档目录",
                plugin.display_name
            ),
        )
    } else if !fallback_scopes.is_empty() {
        let mut combined = fallback_scopes;
        combined.extend(existing_scopes);
        let conf = if plugin.priority >= 80 { 85 } else { 72 };
        (
            MatchQuality::FallbackOnly,
            combined,
            conf,
            conf >= 85,
            format!(
                "L1 命中 {} 插件（存档目录尚未创建，已生成标准引擎模板规则）",
                plugin.display_name
            ),
        )
    } else {
        return None;
    };

    let rule = SaveRuleDocument {
        schema_version: RULE_SCHEMA_VERSION,
        game_id: game_id.to_string(),
        source: RuleSource::EnginePlugin,
        confidence,
        steam_id_format: None,
        scopes: chosen_scopes,
        notes: vec![explanation.clone()],
    };

    Some(EvaluatedPluginMatch {
        quality,
        populated_file_scopes,
        result: PluginMatchResult {
            plugin_id: plugin.id.clone(),
            display_name: plugin.display_name.clone(),
            confidence,
            direct_activate,
            rule,
            hint_roots,
            explanation,
        },
    })
}

fn dir_has_matching_save_files(canonical_root: &Path, rule: &FileScopeRule) -> bool {
    if !canonical_root.is_dir() {
        return false;
    }
    let matcher = CompiledFileScopeMatcher::new(canonical_root.to_path_buf(), rule);
    let mut walk = WalkDir::new(canonical_root).follow_links(false);
    if let Some(depth) = matcher.max_walk_depth() {
        walk = walk.max_depth(depth);
    } else {
        walk = walk.max_depth(4);
    }
    let mut visited = 0usize;
    for entry in walk.into_iter().flatten() {
        if !entry.file_type().is_file() {
            continue;
        }
        visited += 1;
        if visited > MAX_POPULATED_CHECK_FILES {
            break;
        }
        if matcher.classify_abs_path(entry.path()) == ScopePathMatch::Included {
            return true;
        }
    }
    false
}

fn collect_bounded_rel_files(root: &Path) -> Vec<String> {
    let mut files = Vec::new();
    let iter = WalkDir::new(root)
        .max_depth(MAX_SCAN_DEPTH)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| {
            if e.depth() > 0 && e.file_type().is_dir() {
                let name = e.file_name().to_string_lossy();
                if name.eq_ignore_ascii_case("node_modules") || name.eq_ignore_ascii_case(".git") {
                    return false;
                }
            }
            true
        });
    for entry in iter.flatten() {
        if files.len() >= MAX_SCAN_ENTRIES {
            break;
        }
        if !entry.file_type().is_file() {
            continue;
        }
        if let Ok(rel) = entry.path().strip_prefix(root) {
            files.push(rel.to_string_lossy().replace('\\', "/"));
        }
    }
    files
}

fn compile_globset(patterns: &[String]) -> Option<GlobSet> {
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

fn matches_detect(detect: &DetectCondition, rel_files: &[String]) -> bool {
    let lower_files: Vec<String> = rel_files.iter().map(|f| f.to_ascii_lowercase()).collect();

    if let Some(none_set) = compile_globset(&detect.none_glob) {
        if lower_files.iter().any(|f| none_set.is_match(f)) {
            return false;
        }
    }

    for required in &detect.all_glob {
        let Ok(glob) = Glob::new(&required.to_ascii_lowercase()) else {
            return false;
        };
        let matcher = glob.compile_matcher();
        if !lower_files.iter().any(|f| matcher.is_match(f)) {
            return false;
        }
    }

    if !detect.any_glob.is_empty() {
        let Some(any_set) = compile_globset(&detect.any_glob) else {
            return false;
        };
        if !lower_files.iter().any(|f| any_set.is_match(f)) {
            return false;
        }
    }

    !detect.all_glob.is_empty() || !detect.any_glob.is_empty()
}
