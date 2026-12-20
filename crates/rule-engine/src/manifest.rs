use crate::error::RuleEngineError;
use crate::model::{LudusaviCodec, LudusaviGameEntry, SaveRuleDocument};
use crate::path_vars::PathResolver;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

pub const MANIFEST_BIN_SCHEMA_VERSION: u32 = 1;
const MANIFEST_BIN_MAGIC: &[u8; 4] = b"GSMF";
const EMBEDDED_SEED_MANIFEST_YAML: &str = include_str!("../../../rules/manifest/seed-manifest.yaml");

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompiledManifestIndex {
    pub schema_version: u32,
    pub upstream_etag: Option<String>,
    pub compiled_at: i64,
    pub by_steam_id: HashMap<u32, Vec<u32>>,
    pub by_gog_id: HashMap<u64, Vec<u32>>,
    pub by_norm_title: HashMap<String, Vec<u32>>,
    pub entries: Vec<LudusaviGameEntry>,
}

impl CompiledManifestIndex {
    pub fn compile_from_ludusavi_yaml(
        yaml_str: &str,
        upstream_etag: Option<String>,
    ) -> Result<Self, RuleEngineError> {
        let raw_map: BTreeMap<String, LudusaviGameEntry> = serde_yaml::from_str(yaml_str)?;
        let mut by_steam_id: HashMap<u32, Vec<u32>> = HashMap::new();
        let mut by_gog_id: HashMap<u64, Vec<u32>> = HashMap::new();
        let mut by_norm_title: HashMap<String, Vec<u32>> = HashMap::new();
        let mut entries = Vec::with_capacity(raw_map.len());

        for (title, mut entry) in raw_map {
            entry.title = title.clone();
            let idx = entries.len() as u32;
            if let Some(steam_id) = entry.steam.as_ref().and_then(|s| s.id) {
                by_steam_id.entry(steam_id).or_default().push(idx);
            }
            if let Some(gog_id) = entry.gog.as_ref().and_then(|g| g.id) {
                by_gog_id.entry(gog_id).or_default().push(idx);
            }
            let norm = normalize_title(&title);
            if !norm.is_empty() {
                by_norm_title.entry(norm).or_default().push(idx);
            }
            entries.push(entry);
        }

        Ok(Self {
            schema_version: MANIFEST_BIN_SCHEMA_VERSION,
            upstream_etag,
            compiled_at: now_unix(),
            by_steam_id,
            by_gog_id,
            by_norm_title,
            entries,
        })
    }

    pub fn from_embedded_seed() -> Result<Self, RuleEngineError> {
        Self::compile_from_ludusavi_yaml(EMBEDDED_SEED_MANIFEST_YAML, Some("seed-v1".to_string()))
    }

    pub fn to_binary_bytes(&self) -> Result<Vec<u8>, RuleEngineError> {
        let raw = postcard::to_stdvec(self)
            .map_err(|e| RuleEngineError::BinaryCodec(format!("postcard encode: {e}")))?;
        let compressed = zstd::encode_all(raw.as_slice(), 3)
            .map_err(|e| RuleEngineError::BinaryCodec(format!("zstd encode: {e}")))?;
        let mut out = Vec::with_capacity(4 + compressed.len());
        out.extend_from_slice(MANIFEST_BIN_MAGIC);
        out.extend_from_slice(&compressed);
        Ok(out)
    }

    pub fn from_binary_bytes(bytes: &[u8]) -> Result<Self, RuleEngineError> {
        if bytes.len() < 4 || &bytes[..4] != MANIFEST_BIN_MAGIC {
            return Err(RuleEngineError::BinaryCodec(
                "无效的 manifest.bin 魔数头".to_string(),
            ));
        }
        let decompressed = zstd::decode_all(&bytes[4..])
            .map_err(|e| RuleEngineError::BinaryCodec(format!("zstd decode: {e}")))?;
        let parsed: Self = postcard::from_bytes(&decompressed)
            .map_err(|e| RuleEngineError::BinaryCodec(format!("postcard decode: {e}")))?;
        if parsed.schema_version != MANIFEST_BIN_SCHEMA_VERSION {
            return Err(RuleEngineError::BinaryCodec(format!(
                "不支持的索引版本：{}",
                parsed.schema_version
            )));
        }
        Ok(parsed)
    }

    pub fn entry_count(&self) -> usize {
        self.entries.len()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchedManifest {
    NotModified,
    Updated { yaml: String, etag: Option<String> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManifestRefreshStatus {
    UpToDate,
    Updated { entry_count: usize, etag: Option<String> },
}

/// 可插拔远端拉取器（Phase 1 保持核心同步零网络依赖，测试与在线刷新通过 Trait 注入）
pub trait ManifestFetcher: Send + Sync {
    fn fetch_if_modified(&self, url: &str, etag: Option<&str>) -> Result<FetchedManifest, RuleEngineError>;
}

pub struct FileManifestRepository {
    cache_bin_path: PathBuf,
}

impl FileManifestRepository {
    pub fn new(cache_bin_path: PathBuf) -> Self {
        Self { cache_bin_path }
    }

    pub fn load_index(&self) -> Result<Arc<CompiledManifestIndex>, RuleEngineError> {
        if self.cache_bin_path.exists() {
            if let Ok(bytes) = fs::read(&self.cache_bin_path) {
                if let Ok(index) = CompiledManifestIndex::from_binary_bytes(&bytes) {
                    return Ok(Arc::new(index));
                }
            }
        }
        let seed = CompiledManifestIndex::from_embedded_seed()?;
        let _ = self.persist_atomic(&seed);
        Ok(Arc::new(seed))
    }

    /// 从上游或本地文件导入完整 Ludusavi `manifest.yaml` 并原子替换 `manifest.bin`
    pub fn import_yaml_file(&self, yaml_path: &Path) -> Result<Arc<CompiledManifestIndex>, RuleEngineError> {
        let yaml = fs::read_to_string(yaml_path)?;
        let etag = Some(blake3::hash(yaml.as_bytes()).to_hex().to_string());
        let compiled = CompiledManifestIndex::compile_from_ludusavi_yaml(&yaml, etag)?;
        self.persist_atomic(&compiled)?;
        Ok(Arc::new(compiled))
    }

    pub fn refresh_from_fetcher(
        &self,
        fetcher: &dyn ManifestFetcher,
        url: &str,
    ) -> Result<ManifestRefreshStatus, RuleEngineError> {
        let current_etag = self
            .load_index()
            .ok()
            .and_then(|idx| idx.upstream_etag.clone());
        match fetcher.fetch_if_modified(url, current_etag.as_deref())? {
            FetchedManifest::NotModified => Ok(ManifestRefreshStatus::UpToDate),
            FetchedManifest::Updated { yaml, etag } => {
                let compiled = CompiledManifestIndex::compile_from_ludusavi_yaml(&yaml, etag.clone())?;
                let entry_count = compiled.entry_count();
                self.persist_atomic(&compiled)?;
                Ok(ManifestRefreshStatus::Updated { entry_count, etag })
            }
        }
    }

    fn persist_atomic(&self, index: &CompiledManifestIndex) -> Result<(), RuleEngineError> {
        if let Some(parent) = self.cache_bin_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let bytes = index.to_binary_bytes()?;
        let tmp = self.cache_bin_path.with_extension("bin.tmp");
        fs::write(&tmp, &bytes)?;
        if self.cache_bin_path.exists() {
            let _ = fs::remove_file(&self.cache_bin_path);
        }
        fs::rename(&tmp, &self.cache_bin_path)?;
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct ManifestMatchQuery<'a> {
    pub game_id: &'a str,
    pub install_root: &'a Path,
    pub steam_app_id: Option<u32>,
    pub gog_id: Option<u64>,
    pub candidate_titles: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct ManifestMatchResult {
    pub confidence: u8,
    pub rule: SaveRuleDocument,
    pub matched_title: String,
    pub explanation: String,
}

pub fn match_manifest(
    index: &CompiledManifestIndex,
    resolver: &dyn PathResolver,
    query: &ManifestMatchQuery<'_>,
) -> Result<Option<ManifestMatchResult>, RuleEngineError> {
    // 1. 精确 Steam AppID 通道（置信度 95）
    if let Some(steam_id) = query.steam_app_id {
        if let Some(indices) = index.by_steam_id.get(&steam_id) {
            if let Some(entry) = pick_unique_or_existing(index, indices, resolver, query.install_root) {
                let rule = LudusaviCodec::from_ludusavi_entry(query.game_id, entry, 95)?;
                if !rule.scopes.is_empty() {
                    return Ok(Some(ManifestMatchResult {
                        confidence: 95,
                        rule,
                        matched_title: entry.title.clone(),
                        explanation: format!("L0 精确命中 Steam AppID {steam_id}（{}）", entry.title),
                    }));
                }
            }
        }
    }

    // 2. 精确 GOG ID 通道（置信度 95）
    if let Some(gog_id) = query.gog_id {
        if let Some(indices) = index.by_gog_id.get(&gog_id) {
            if let Some(entry) = pick_unique_or_existing(index, indices, resolver, query.install_root) {
                let rule = LudusaviCodec::from_ludusavi_entry(query.game_id, entry, 95)?;
                if !rule.scopes.is_empty() {
                    return Ok(Some(ManifestMatchResult {
                        confidence: 95,
                        rule,
                        matched_title: entry.title.clone(),
                        explanation: format!("L0 精确命中 GOG ID {gog_id}（{}）", entry.title),
                    }));
                }
            }
        }
    }

    // 3. 元数据 / 标题归一化通道 + 磁盘存在性验真 + 多候选歧义保护
    for raw_title in &query.candidate_titles {
        let norm = normalize_title(raw_title);
        if norm.is_empty() {
            continue;
        }
        let Some(indices) = index.by_norm_title.get(&norm) else {
            continue;
        };
        if indices.len() == 1 {
            let entry = &index.entries[indices[0] as usize];
            let exists_on_disk = entry_has_existing_path(entry, resolver, query.install_root);
            let confidence = if exists_on_disk { 90 } else { 85 };
            let rule = LudusaviCodec::from_ludusavi_entry(query.game_id, entry, confidence)?;
            if !rule.scopes.is_empty() {
                return Ok(Some(ManifestMatchResult {
                    confidence,
                    rule,
                    matched_title: entry.title.clone(),
                    explanation: if exists_on_disk {
                        format!("L0 标题匹配且本机已验证存在存档目录（{}）", entry.title)
                    } else {
                        format!("L0 唯一标题匹配知识库词条（{}）", entry.title)
                    },
                }));
            }
        } else {
            // 多候选同名歧义：仅当且仅有一个词条在本机存在真实路径时才消歧，否则绝不盲选
            let existing: Vec<&LudusaviGameEntry> = indices
                .iter()
                .map(|i| &index.entries[*i as usize])
                .filter(|e| entry_has_existing_path(e, resolver, query.install_root))
                .collect();
            if existing.len() == 1 {
                let entry = existing[0];
                let rule = LudusaviCodec::from_ludusavi_entry(query.game_id, entry, 88)?;
                if !rule.scopes.is_empty() {
                    return Ok(Some(ManifestMatchResult {
                        confidence: 88,
                        rule,
                        matched_title: entry.title.clone(),
                        explanation: format!("L0 多词条同名经本机路径验真消歧（{}）", entry.title),
                    }));
                }
            }
        }
    }

    Ok(None)
}

fn pick_unique_or_existing<'a>(
    index: &'a CompiledManifestIndex,
    indices: &[u32],
    resolver: &dyn PathResolver,
    install_root: &Path,
) -> Option<&'a LudusaviGameEntry> {
    if indices.len() == 1 {
        return index.entries.get(indices[0] as usize);
    }
    let existing: Vec<&LudusaviGameEntry> = indices
        .iter()
        .filter_map(|i| index.entries.get(*i as usize))
        .filter(|e| entry_has_existing_path(e, resolver, install_root))
        .collect();
    if existing.len() == 1 {
        Some(existing[0])
    } else {
        index.entries.get(*indices.first()? as usize)
    }
}

fn entry_has_existing_path(
    entry: &LudusaviGameEntry,
    resolver: &dyn PathResolver,
    install_root: &Path,
) -> bool {
    let Ok(doc) = LudusaviCodec::from_ludusavi_entry("probe", entry, 80) else {
        return false;
    };
    doc.scopes.iter().any(|scope| match scope {
        crate::model::ScopeRule::File(f) => resolver
            .resolve_file_template(&f.root, install_root, None)
            .map(|r| r.canonical_root.exists())
            .unwrap_or(false),
        crate::model::ScopeRule::Registry(_) => false,
    })
}

pub fn normalize_title(raw: &str) -> String {
    raw.chars()
        .filter(|c| c.is_alphanumeric() || *c == ' ')
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}
