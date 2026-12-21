use crate::discovery::extract_pe_version_info;
use crate::error::RuleEngineError;
use crate::model::{
    FileScopePolicy, FileScopeRule, RegistryScopeRule, RuleSource, SaveRuleDocument, ScopeRule,
    DEFAULT_MAX_FILE_BYTES, DEFAULT_MAX_FILE_COUNT, RULE_SCHEMA_VERSION,
};
use crate::path_vars::PathResolver;
use globset::{Glob, GlobSet, GlobSetBuilder};
use regex::Regex;
use serde::Deserialize;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

const MAX_SCAN_DEPTH: usize = 4;
const MAX_SCAN_ENTRIES: usize = 4_000;
const MAX_EXTRACTOR_FILE_BYTES: u64 = 16 * 1024 * 1024;

const BUILTIN_ENGINE_YAMLS: &[(&str, &str)] = &[
    ("unity.yaml", include_str!("../../../rules/engines/unity.yaml")),
    ("unreal.yaml", include_str!("../../../rules/engines/unreal.yaml")),
    ("rpgm-mz.yaml", include_str!("../../../rules/engines/rpgm-mz.yaml")),
    ("rpgm-mv.yaml", include_str!("../../../rules/engines/rpgm-mv.yaml")),
    ("renpy.yaml", include_str!("../../../rules/engines/renpy.yaml")),
    ("godot.yaml", include_str!("../../../rules/engines/godot.yaml")),
    ("gamemaker.yaml", include_str!("../../../rules/engines/gamemaker.yaml")),
    ("kirikiri.yaml", include_str!("../../../rules/engines/kirikiri.yaml")),
    ("nwjs-electron.yaml", include_str!("../../../rules/engines/nwjs-electron.yaml")),
    ("emu-goldberg.yaml", include_str!("../../../rules/engines/emu-goldberg.yaml")),
    ("emu-rune-codex.yaml", include_str!("../../../rules/engines/emu-rune-codex.yaml")),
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

    /// 扫描目标游戏目录，按优先级评估所有 YAML 插件并合并最高信噪比规则。
    pub fn match_directory(
        &self,
        game_id: &str,
        install_root: &Path,
        executable_rel: &Path,
        resolver: &dyn PathResolver,
    ) -> Result<Option<PluginMatchResult>, RuleEngineError> {
        let rel_files = collect_bounded_rel_files(install_root);
        let exe_abs = install_root.join(executable_rel);

        for plugin in &self.plugins {
            if !matches_detect(&plugin.detect, &rel_files) {
                continue;
            }
            let vars = run_extractors(&plugin.extractors, install_root, &exe_abs, &rel_files);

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
                        let scope = ScopeRule::File(FileScopeRule {
                            id: id.clone(),
                            root: expanded_root.clone(),
                            policy: *policy,
                            include: include.clone(),
                            exclude: exclude.clone(),
                            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
                            max_file_count: DEFAULT_MAX_FILE_COUNT,
                        });
                        let exists = resolver
                            .resolve_file_template(&expanded_root, install_root, None)
                            .map(|r| r.canonical_root.exists())
                            .unwrap_or(false);
                        if exists {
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
                        // 注册表项随文件范围一起纳入保护
                        existing_scopes.push(scope);
                    }
                }
            }

            let has_existing_file_scope = existing_scopes
                .iter()
                .any(|s| matches!(s, ScopeRule::File(_)));

            let (chosen_scopes, confidence, direct_activate, explanation) = if has_existing_file_scope {
                (
                    existing_scopes,
                    88,
                    plugin.direct_activate_if_exists,
                    format!(
                        "L1 命中 {} 插件且本机已定位到真实存档目录",
                        plugin.display_name
                    ),
                )
            } else if !fallback_scopes.is_empty() {
                // 全新未启动过、尚未建目录的游戏：保留高可信规则，同时给出先验提示供首次游玩 L2 验证
                let mut combined = fallback_scopes;
                combined.extend(existing_scopes);
                let conf = if plugin.priority >= 80 { 85 } else { 72 };
                (
                    combined,
                    conf,
                    conf >= 85,
                    format!(
                        "L1 命中 {} 插件（存档目录尚未创建，已生成标准引擎模板规则）",
                        plugin.display_name
                    ),
                )
            } else {
                continue;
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

            return Ok(Some(PluginMatchResult {
                plugin_id: plugin.id.clone(),
                display_name: plugin.display_name.clone(),
                confidence,
                direct_activate,
                rule,
                hint_roots,
                explanation,
            }));
        }

        Ok(None)
    }
}

fn collect_bounded_rel_files(root: &Path) -> Vec<String> {
    let mut files = Vec::new();
    for entry in WalkDir::new(root)
        .max_depth(MAX_SCAN_DEPTH)
        .follow_links(false)
        .into_iter()
        .flatten()
    {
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

fn find_first_matching_file(
    install_root: &Path,
    rel_files: &[String],
    source_glob: &str,
) -> Option<PathBuf> {
    let matcher = Glob::new(&source_glob.to_ascii_lowercase())
        .ok()?
        .compile_matcher();
    rel_files
        .iter()
        .find(|f| matcher.is_match(f.to_ascii_lowercase()))
        .map(|rel| install_root.join(rel))
}

fn read_bounded_bytes(path: &Path) -> Option<Vec<u8>> {
    let meta = fs::metadata(path).ok()?;
    if meta.len() > MAX_EXTRACTOR_FILE_BYTES {
        return None;
    }
    fs::read(path).ok()
}

fn run_extractors(
    extractors: &[ExtractorSpec],
    install_root: &Path,
    exe_abs: &Path,
    rel_files: &[String],
) -> HashMap<String, String> {
    let mut vars = HashMap::new();
    for ext in extractors {
        match ext {
            ExtractorSpec::DirName { output } => {
                if let Some(name) = install_root.file_name().and_then(|s| s.to_str()) {
                    let clean = sanitize_extracted_segment(name);
                    if !clean.is_empty() {
                        vars.entry(output.clone()).or_insert(clean);
                    }
                }
            }
            ExtractorSpec::TextTrim { source_glob, output } => {
                if let Some(path) = find_first_matching_file(install_root, rel_files, source_glob) {
                    if let Some(bytes) = read_bounded_bytes(&path) {
                        if let Ok(text) = String::from_utf8(bytes) {
                            let val = text
                                .lines()
                                .map(str::trim)
                                .find(|l| !l.is_empty() && !l.starts_with('#'))
                                .map(sanitize_extracted_relpath)
                                .unwrap_or_default();
                            if !val.is_empty() {
                                vars.entry(output.clone()).or_insert(val);
                            }
                        }
                    }
                }
            }
            ExtractorSpec::IniKey {
                source_glob,
                section,
                key,
                output,
            } => {
                if let Some(path) = find_first_matching_file(install_root, rel_files, source_glob) {
                    if let Some(bytes) = read_bounded_bytes(&path) {
                        let text = String::from_utf8_lossy(&bytes);
                        if let Some(val) = parse_ini_key(&text, section.as_deref(), key) {
                            let clean = sanitize_extracted_segment(&val);
                            if !clean.is_empty() {
                                vars.entry(output.clone()).or_insert(clean);
                            }
                        }
                    }
                }
            }
            ExtractorSpec::JsonPointer {
                source_glob,
                pointer,
                output,
            } => {
                if let Some(path) = find_first_matching_file(install_root, rel_files, source_glob) {
                    if let Some(bytes) = read_bounded_bytes(&path) {
                        if let Ok(val) = serde_json::from_slice::<serde_json::Value>(&bytes) {
                            if let Some(s) = val.pointer(pointer).and_then(|v| v.as_str()) {
                                let clean = sanitize_extracted_segment(s);
                                if !clean.is_empty() {
                                    vars.entry(output.clone()).or_insert(clean);
                                }
                            }
                        }
                    }
                }
            }
            ExtractorSpec::RegexFile {
                source_glob,
                pattern,
                group,
                output,
            } => {
                if let Some(path) = find_first_matching_file(install_root, rel_files, source_glob) {
                    if let (Some(bytes), Ok(re)) = (read_bounded_bytes(&path), Regex::new(pattern)) {
                        let text = String::from_utf8_lossy(&bytes);
                        if let Some(caps) = re.captures(&text) {
                            if let Some(m) = caps.get(*group) {
                                let clean = sanitize_extracted_relpath(m.as_str());
                                if !clean.is_empty() {
                                    vars.entry(output.clone()).or_insert(clean);
                                }
                            }
                        }
                    }
                }
            }
            ExtractorSpec::UnityGlobalGameManagers {
                source_glob,
                company_var,
                product_var,
            } => {
                if let Some(path) = find_first_matching_file(install_root, rel_files, source_glob) {
                    if let Some(bytes) = read_bounded_bytes(&path) {
                        if let Some((company, product)) = parse_unity_company_product(&bytes) {
                            vars.entry(company_var.clone()).or_insert(company);
                            vars.entry(product_var.clone()).or_insert(product);
                        }
                    }
                }
                // 若二进制未提取到，尝试 PE VersionInfo 兜底
                if !vars.contains_key(company_var) || !vars.contains_key(product_var) {
                    if let Some(pe) = extract_pe_version_info(exe_abs) {
                        if let Some(c) = pe.company_name.map(|s| sanitize_extracted_segment(&s)).filter(|s| !s.is_empty()) {
                            vars.entry(company_var.clone()).or_insert(c);
                        }
                        if let Some(p) = pe.product_name.map(|s| sanitize_extracted_segment(&s)).filter(|s| !s.is_empty()) {
                            vars.entry(product_var.clone()).or_insert(p);
                        }
                    }
                }
            }
            ExtractorSpec::GodotProjectConfig {
                source_glob,
                name_var,
                custom_dir_var,
            } => {
                if let Some(path) = find_first_matching_file(install_root, rel_files, source_glob) {
                    if let Some(bytes) = read_bounded_bytes(&path) {
                        let text = String::from_utf8_lossy(&bytes);
                        if let Some(name) = parse_ini_key(&text, Some("application"), "config/name") {
                            let clean = sanitize_extracted_segment(&name);
                            if !clean.is_empty() {
                                vars.entry(name_var.clone()).or_insert(clean);
                            }
                        }
                        let use_custom = parse_ini_key(
                            &text,
                            Some("application"),
                            "config/use_custom_user_dir",
                        )
                        .map(|v| v.eq_ignore_ascii_case("true"))
                        .unwrap_or(false);
                        if use_custom {
                            if let Some(custom) = parse_ini_key(
                                &text,
                                Some("application"),
                                "config/custom_user_dir_name",
                            ) {
                                let clean = sanitize_extracted_relpath(&custom);
                                if !clean.is_empty() {
                                    vars.entry(custom_dir_var.clone()).or_insert(clean);
                                }
                            }
                        }
                    }
                }
            }
            ExtractorSpec::PeVersionInfo {
                company_var,
                product_var,
            } => {
                if let Some(pe) = extract_pe_version_info(exe_abs) {
                    if let (Some(var), Some(val)) = (company_var, pe.company_name) {
                        let clean = sanitize_extracted_segment(&val);
                        if !clean.is_empty() {
                            vars.entry(var.clone()).or_insert(clean);
                        }
                    }
                    if let (Some(var), Some(val)) = (product_var, pe.product_name) {
                        let clean = sanitize_extracted_segment(&val);
                        if !clean.is_empty() {
                            vars.entry(var.clone()).or_insert(clean);
                        }
                    }
                }
            }
        }
    }
    vars
}

fn substitute_vars(template: &str, vars: &HashMap<String, String>) -> Option<String> {
    let mut result = template.to_string();
    for (k, v) in vars {
        let placeholder = format!("${{{k}}}");
        if result.contains(&placeholder) {
            result = result.replace(&placeholder, v);
        }
    }
    if result.contains("${") {
        None
    } else {
        Some(result)
    }
}

fn parse_ini_key(content: &str, target_section: Option<&str>, target_key: &str) -> Option<String> {
    let mut current_section = String::new();
    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            current_section = line[1..line.len() - 1].trim().to_string();
            continue;
        }
        if let Some(sec) = target_section {
            if !current_section.eq_ignore_ascii_case(sec) {
                continue;
            }
        }
        if let Some((k, v)) = line.split_once('=') {
            if k.trim().eq_ignore_ascii_case(target_key) {
                let cleaned = v.trim().trim_matches('"').trim_matches('\'').to_string();
                if !cleaned.is_empty() {
                    return Some(cleaned);
                }
            }
        }
    }
    None
}

/// 从 Unity `globalgamemanagers` PlayerSettings 序列化流中提取 `(companyName, productName)`。
/// 实测覆盖 Unity 2019 / 2021 / 2022 / 2023 / Unity 6 (6000.x)：
/// 1. 优先匹配文本调试格式与测试哨兵 `PlayerSettings\0`；
/// 2. 锚定 `PlayerSettings` 内部固定出现的 `public.app-category.` 字符串，向前 768B 窗口内提取首个合法对齐 `(company, product)` 字符串对；
/// 3. 兼容不含 `public.app-category.` 的早期 Unity，在前 16 KiB 内定位首个合法非版本号对齐字符串对。
pub fn parse_unity_company_product(bytes: &[u8]) -> Option<(String, String)> {
    // 兼容文本/合成格式（便于轻量测试及某些 Unity 调试配置）
    if let Ok(as_text) = std::str::from_utf8(bytes) {
        if let (Some(c), Some(p)) = (
            parse_ini_key(as_text, None, "companyName"),
            parse_ini_key(as_text, None, "productName"),
        ) {
            return Some((sanitize_extracted_segment(&c), sanitize_extracted_segment(&p)));
        }
    }

    const MARKER: &[u8] = b"PlayerSettings\0";
    if let Some(pos) = find_subslice(bytes, MARKER) {
        if let Some(pair) = read_two_aligned_strings(&bytes[pos + MARKER.len()..]) {
            return Some(pair);
        }
    }

    // 锚点法：真实 Unity globalgamemanagers 中 `public.app-category.` 紧随 companyName/productName 后约 280~450 字节
    const APP_CAT_ANCHOR: &[u8] = b"public.app-category.";
    if let Some(anchor_pos) = find_subslice(bytes, APP_CAT_ANCHOR) {
        let win_start = (anchor_pos.saturating_sub(768) + 3) & !3;
        let win_end = anchor_pos.saturating_sub(16);
        if let Some(pair) = scan_aligned_ident_pair(bytes, win_start, win_end) {
            return Some(pair);
        }
    }

    // 早期 Unity 兜底：在前 16 KiB 的 PlayerSettings 区域定位首个合法非版本号双字符串对
    let early_end = bytes.len().saturating_sub(16).min(16_384);
    scan_aligned_ident_pair(bytes, 0, early_end)
}

fn scan_aligned_ident_pair(bytes: &[u8], start: usize, end: usize) -> Option<(String, String)> {
    let mut offset = (start + 3) & !3;
    while offset < end {
        if let Some((s1, next1)) = read_aligned_string(bytes, offset) {
            if looks_like_unity_ident(&s1) {
                if let Some((s2, _)) = read_aligned_string(bytes, next1) {
                    if looks_like_unity_ident(&s2) {
                        return Some((
                            sanitize_extracted_segment(&s1),
                            sanitize_extracted_segment(&s2),
                        ));
                    }
                }
            }
        }
        offset += 4;
    }
    None
}

fn read_two_aligned_strings(slice: &[u8]) -> Option<(String, String)> {
    let (s1, next1) = read_aligned_string(slice, 0)?;
    let (s2, _) = read_aligned_string(slice, next1)?;
    if looks_like_unity_ident(&s1) && looks_like_unity_ident(&s2) {
        Some((
            sanitize_extracted_segment(&s1),
            sanitize_extracted_segment(&s2),
        ))
    } else {
        None
    }
}

fn read_aligned_string(bytes: &[u8], offset: usize) -> Option<(String, usize)> {
    if offset + 4 > bytes.len() {
        return None;
    }
    let len = u32::from_le_bytes(bytes[offset..offset + 4].try_into().ok()?) as usize;
    if len == 0 || len > 96 || offset + 4 + len > bytes.len() {
        return None;
    }
    let text = std::str::from_utf8(&bytes[offset + 4..offset + 4 + len]).ok()?;
    let padded = (len + 3) & !3;
    let next = offset + 4 + padded;
    if next > bytes.len() {
        return None;
    }
    // 对齐填充字节必须为 0
    if bytes[offset + 4 + len..next].iter().any(|b| *b != 0) {
        return None;
    }
    Some((text.to_string(), next))
}

fn looks_like_unity_ident(s: &str) -> bool {
    let trimmed = s.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return false;
    }
    if trimmed
        .chars()
        .any(|c| c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
    {
        return false;
    }
    // 必须包含至少一个字母或中日韩文字，绝不把 `1.0`、`0.1`、`2022.3` 等纯数字/版本号误判为公司/产品名
    if !trimmed.chars().any(|c| c.is_alphabetic()) {
        return false;
    }
    // 排除 Unity 内置画质档位、输入轴、版本号前缀等常见非产品名字符串
    let lower = trimmed.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "very low"
            | "low"
            | "medium"
            | "high"
            | "very high"
            | "ultra"
            | "fantastic"
            | "beautiful"
            | "good"
            | "simple"
            | "fast"
            | "fastest"
            | "horizontal"
            | "vertical"
            | "left"
            | "right"
            | "up"
            | "down"
            | "submit"
            | "cancel"
            | "fire1"
            | "fire2"
            | "fire3"
            | "jump"
            | "mouse x"
            | "mouse y"
            | "mouse scrollwheel"
    ) || lower.starts_with("public.app-category.")
    {
        return false;
    }
    // 排除形如 `v1.0` / `v1.00` 的短版本字面量
    if lower.starts_with('v')
        && lower.len() <= 8
        && lower[1..].chars().all(|c| c.is_ascii_digit() || c == '.')
        && lower[1..].chars().any(|c| c.is_ascii_digit())
    {
        return false;
    }
    true
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn sanitize_extracted_segment(raw: &str) -> String {
    raw.trim()
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
        .collect::<String>()
        .trim()
        .to_string()
}

fn sanitize_extracted_relpath(raw: &str) -> String {
    raw.trim()
        .replace('\\', "/")
        .split('/')
        .map(sanitize_extracted_segment)
        .filter(|s| !s.is_empty() && s != "." && s != "..")
        .collect::<Vec<_>>()
        .join("/")
}
