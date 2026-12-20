use crate::error::RuleEngineError;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const RULE_SCHEMA_VERSION: u32 = 2;
pub const DEFAULT_MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;
pub const DEFAULT_MAX_FILE_COUNT: usize = 2_000;

fn default_max_file_bytes() -> u64 {
    DEFAULT_MAX_FILE_BYTES
}

fn default_max_file_count() -> usize {
    DEFAULT_MAX_FILE_COUNT
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SaveRuleDocument {
    pub schema_version: u32,
    pub game_id: String,
    pub source: RuleSource,
    pub confidence: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steam_id_format: Option<SteamIdFormat>,
    pub scopes: Vec<ScopeRule>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleSource {
    Manifest,
    EnginePlugin,
    EtwLearned,
    UserManual,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SteamIdFormat {
    Steam3,
    Steam64,
    Hex,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ScopeRule {
    File(FileScopeRule),
    Registry(RegistryScopeRule),
}

impl ScopeRule {
    pub fn id(&self) -> &str {
        match self {
            Self::File(f) => &f.id,
            Self::Registry(r) => &r.id,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FileScopeRule {
    pub id: String,
    pub root: String,
    pub policy: FileScopePolicy,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub include: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude: Vec<String>,
    #[serde(default = "default_max_file_bytes")]
    pub max_file_bytes: u64,
    #[serde(default = "default_max_file_count")]
    pub max_file_count: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileScopePolicy {
    ExplicitFiles,
    IncludeGlobs,
    WholeSubtree,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RegistryScopeRule {
    pub id: String,
    pub root: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub include_values: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude_values: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude_subkeys: Vec<String>,
}

/// 兼容 Ludusavi manifest.yaml 单个游戏词条的精简结构（支持直接反序列化官方 20,000+ manifest.yaml）
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct LudusaviGameEntry {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub steam: Option<LudusaviSteamMeta>,
    #[serde(default)]
    pub gog: Option<LudusaviGogMeta>,
    #[serde(default)]
    pub files: BTreeMap<String, LudusaviConstraint>,
    #[serde(default)]
    pub registry: BTreeMap<String, LudusaviConstraint>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct LudusaviSteamMeta {
    pub id: Option<u32>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct LudusaviGogMeta {
    pub id: Option<u64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct LudusaviConstraint {
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub when: Vec<LudusaviWhen>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct LudusaviWhen {
    pub os: Option<String>,
    pub store: Option<String>,
}

impl LudusaviConstraint {
    pub fn applies_to_windows(&self) -> bool {
        if self.when.is_empty() {
            return true;
        }
        self.when
            .iter()
            .any(|w| w.os.as_deref().map(|o| o.eq_ignore_ascii_case("windows")).unwrap_or(true))
    }

    pub fn is_save_or_untagged(&self) -> bool {
        if self.tags.is_empty() {
            return true;
        }
        self.tags
            .iter()
            .any(|t| t.eq_ignore_ascii_case("save") || t.eq_ignore_ascii_case("config"))
    }

    pub fn has_save_tag(&self) -> bool {
        self.tags.iter().any(|t| t.eq_ignore_ascii_case("save"))
    }
}

pub struct LudusaviCodec;

impl LudusaviCodec {
    /// 将 Ludusavi 单条词条转为内部 `SaveRuleDocument`（仅提取 Windows 适用条目，并优先按 root 归并 glob）
    pub fn from_ludusavi_entry(
        game_id: &str,
        entry: &LudusaviGameEntry,
        confidence: u8,
    ) -> Result<SaveRuleDocument, RuleEngineError> {
        let mut grouped_globs: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut whole_roots: Vec<String> = Vec::new();
        let mut uses_steam_id = false;

        let has_explicit_save = entry
            .files
            .values()
            .any(|c| c.applies_to_windows() && c.has_save_tag());

        for (raw_path, constraint) in &entry.files {
            if !constraint.applies_to_windows() {
                continue;
            }
            if has_explicit_save && !constraint.has_save_tag() {
                continue;
            }
            if !constraint.is_save_or_untagged() {
                continue;
            }

            let translated = translate_ludusavi_file_path(raw_path);
            if translated.contains("<steamId>") {
                uses_steam_id = true;
            }
            let (root, glob) = split_root_and_glob(&translated);
            match glob {
                Some(pattern) => {
                    grouped_globs.entry(root).or_default().push(pattern);
                }
                None => {
                    if !whole_roots.contains(&root) {
                        whole_roots.push(root);
                    }
                }
            }
        }

        let mut scopes = Vec::new();
        let mut scope_seq = 1usize;

        for root in whole_roots {
            // 若该 root 同时也有 glob，保留 whole_subtree 并移除冗余 glob 组
            grouped_globs.remove(&root);
            scopes.push(ScopeRule::File(FileScopeRule {
                id: format!("manifest-file-{scope_seq}"),
                root,
                policy: FileScopePolicy::WholeSubtree,
                include: Vec::new(),
                exclude: default_manifest_excludes(),
                max_file_bytes: DEFAULT_MAX_FILE_BYTES,
                max_file_count: DEFAULT_MAX_FILE_COUNT,
            }));
            scope_seq += 1;
        }

        for (root, mut includes) in grouped_globs {
            includes.sort();
            includes.dedup();
            scopes.push(ScopeRule::File(FileScopeRule {
                id: format!("manifest-file-{scope_seq}"),
                root,
                policy: FileScopePolicy::IncludeGlobs,
                include: includes,
                exclude: default_manifest_excludes(),
                max_file_bytes: DEFAULT_MAX_FILE_BYTES,
                max_file_count: DEFAULT_MAX_FILE_COUNT,
            }));
            scope_seq += 1;
        }

        let mut reg_seq = 1usize;
        for (raw_reg, constraint) in &entry.registry {
            if !constraint.applies_to_windows() || !constraint.is_save_or_untagged() {
                continue;
            }
            if let Some(norm_reg) = translate_ludusavi_registry_path(raw_reg) {
                scopes.push(ScopeRule::Registry(RegistryScopeRule {
                    id: format!("manifest-reg-{reg_seq}"),
                    root: norm_reg,
                    include_values: Vec::new(),
                    exclude_values: vec!["Screenmanager *".to_string()],
                    exclude_subkeys: Vec::new(),
                }));
                reg_seq += 1;
            }
        }

        let steam_id_format = if uses_steam_id {
            Some(SteamIdFormat::Steam64)
        } else {
            None
        };

        Ok(SaveRuleDocument {
            schema_version: RULE_SCHEMA_VERSION,
            game_id: game_id.to_string(),
            source: RuleSource::Manifest,
            confidence,
            steam_id_format,
            scopes,
            notes: vec![format!("命中 Ludusavi 知识库词条：{}", entry.title)],
        })
    }

    /// 导出为人类可读且兼容 Ludusavi manifest.yaml 格式的 YAML 字符串
    pub fn to_ludusavi_yaml(
        display_title: &str,
        doc: &SaveRuleDocument,
    ) -> Result<String, RuleEngineError> {
        let mut files = BTreeMap::new();
        let mut registry = BTreeMap::new();
        let win_constraint = LudusaviConstraint {
            tags: vec!["save".to_string()],
            when: vec![LudusaviWhen {
                os: Some("windows".to_string()),
                store: None,
            }],
        };

        for scope in &doc.scopes {
            match scope {
                ScopeRule::File(f) => {
                    let root = to_ludusavi_file_path(&f.root);
                    match f.policy {
                        FileScopePolicy::WholeSubtree => {
                            files.insert(root, win_constraint.clone());
                        }
                        FileScopePolicy::IncludeGlobs | FileScopePolicy::ExplicitFiles => {
                            if f.include.is_empty() {
                                files.insert(root, win_constraint.clone());
                            } else {
                                for pat in &f.include {
                                    let combined = format!(
                                        "{}/{}",
                                        root.trim_end_matches('/'),
                                        pat.trim_start_matches('/')
                                    );
                                    files.insert(combined, win_constraint.clone());
                                }
                            }
                        }
                    }
                }
                ScopeRule::Registry(r) => {
                    let reg = to_ludusavi_registry_path(&r.root);
                    registry.insert(reg, win_constraint.clone());
                }
            }
        }

        #[derive(Serialize)]
        struct ExportEntry {
            #[serde(skip_serializing_if = "BTreeMap::is_empty")]
            files: BTreeMap<String, LudusaviConstraint>,
            #[serde(skip_serializing_if = "BTreeMap::is_empty")]
            registry: BTreeMap<String, LudusaviConstraint>,
        }

        let mut root_map = BTreeMap::new();
        root_map.insert(display_title.to_string(), ExportEntry { files, registry });
        Ok(serde_yaml::to_string(&root_map)?)
    }
}

fn default_manifest_excludes() -> Vec<String> {
    vec![
        "**/*.log".to_string(),
        "**/*.tmp".to_string(),
        "**/*.dmp".to_string(),
        "**/Crashpad/**".to_string(),
        "**/ShaderCache/**".to_string(),
        "**/GPUCache/**".to_string(),
    ]
}

fn translate_ludusavi_file_path(raw: &str) -> String {
    let mut s = raw.trim().replace('\\', "/");
    // 常见 Ludusavi 占位符映射到本系统标准 PathVar
    if let Some(rest) = s.strip_prefix("<home>/Saved Games") {
        s = format!("<winSavedGames>{rest}");
    } else if let Some(rest) = s.strip_prefix("<winDocuments>/Saved Games") {
        s = format!("<winSavedGames>{rest}");
    } else if let Some(rest) = s.strip_prefix("<winPublic>/Documents") {
        s = format!("<winPublicDocuments>{rest}");
    }
    s = s
        .replace("<base>", "<gameRoot>")
        .replace("<storeUserId>", "<steamId>")
        .replace("<winDir>", "<winProgramData>");
    s
}

fn to_ludusavi_file_path(path: &str) -> String {
    let mut s = path.trim().replace('\\', "/");
    if let Some(rest) = s.strip_prefix("<winSavedGames>") {
        s = format!("<home>/Saved Games{rest}");
    } else if let Some(rest) = s.strip_prefix("<winPublicDocuments>") {
        s = format!("<winPublic>/Documents{rest}");
    }
    s = s
        .replace("<gameRoot>", "<base>")
        .replace("<steamId>", "<storeUserId>");
    s
}

fn translate_ludusavi_registry_path(raw: &str) -> Option<String> {
    let unified = raw.trim().replace('/', "\\");
    let upper = unified.to_ascii_uppercase();
    if upper.starts_with("HKEY_CURRENT_USER\\") {
        Some(format!("<hkcu>\\{}", &unified["HKEY_CURRENT_USER\\".len()..]))
    } else if upper.starts_with("HKCU\\") {
        Some(format!("<hkcu>\\{}", &unified["HKCU\\".len()..]))
    } else if upper.starts_with("<HKCU>\\") {
        Some(unified)
    } else {
        None
    }
}

fn to_ludusavi_registry_path(path: &str) -> String {
    let unified = path.trim().replace('\\', "/");
    if let Some(rest) = unified.strip_prefix("<hkcu>/") {
        format!("HKEY_CURRENT_USER/{rest}")
    } else if let Some(rest) = unified.strip_prefix("<HKCU>/") {
        format!("HKEY_CURRENT_USER/{rest}")
    } else {
        unified
    }
}

fn split_root_and_glob(path: &str) -> (String, Option<String>) {
    let parts: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    if let Some(idx) = parts
        .iter()
        .position(|seg| seg.contains('*') || seg.contains('?') || seg.contains('['))
    {
        if idx == 0 {
            return (path.to_string(), None);
        }
        let root = parts[..idx].join("/");
        let glob = parts[idx..].join("/");
        (root, Some(glob))
    } else {
        (parts.join("/"), None)
    }
}
