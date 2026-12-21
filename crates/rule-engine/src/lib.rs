pub mod discovery;
pub mod error;
pub mod identity;
pub mod manifest;
pub mod matcher;
pub mod model;
pub mod path_vars;
pub mod plugins;
pub mod portable_saves;
pub mod scoring;

pub use discovery::{
    discover_games_in_dir, extract_pe_version_info, inspect_single_game_dir, rank_executables,
    DiscoveredGame, ExecutableCandidate, PeMetadata, PlatformSource,
};
pub use error::RuleEngineError;
pub use identity::{
    derive_game_identity, extract_dlsite_work_code, strip_title_noise, GameIdentityFingerprint,
    IdentityBasis, IdentityProbeInput,
};
pub use manifest::{
    match_manifest, normalize_title, CompiledManifestIndex, FetchedManifest,
    FileManifestRepository, ManifestFetcher, ManifestMatchQuery, ManifestMatchResult,
    ManifestRefreshStatus,
};
pub use matcher::{compile_ci_globset, CompiledFileScopeMatcher, ScopePathMatch};
pub use model::{
    FileScopePolicy, FileScopeRule, LudusaviCodec, LudusaviConstraint, LudusaviGameEntry,
    RegistryScopeRule, RuleSource, SaveRuleDocument, ScopeRule, SteamIdFormat,
    DEFAULT_MAX_FILE_BYTES, DEFAULT_MAX_FILE_COUNT, RULE_SCHEMA_VERSION,
};
pub use path_vars::{
    normalize_for_compare, path_starts_with_ci, strip_prefix_ci, strip_verbatim_prefix,
    DefaultPathResolver, MachinePathContext, PathResolver, PathVar, RegistryHive, ResolvedPath,
    ResolvedRegistryPath, SteamIdConfig, TemplateCandidate,
};
pub use plugins::{
    DetectCondition, EnginePluginRegistry, EnginePluginSpec, ExtractorSpec, PluginMatchResult,
    PluginScopeTemplate,
};
pub use portable_saves::{
    discover_portable_relative_scopes, merge_unique_scopes, PortableRelativeDiscovery,
};
pub use scoring::{
    is_shared_non_expandable_root, score_learning_session, CandidateVerdict, EvaluatedPath,
    EvaluatedRegistryKey, LearningTraceSession, ScoreFactor, ScoredRuleProposal,
};

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Debug, Clone)]
pub struct GameProbeInput {
    pub game_id: String,
    pub install_root: PathBuf,
    pub executable_rel: PathBuf,
    pub display_name: Option<String>,
    pub platform_source: PlatformSource,
    pub platform_app_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecognitionTier {
    L0Manifest,
    L1EnginePlugin,
    Unresolved,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecognitionOutcome {
    pub tier: RecognitionTier,
    pub confidence: u8,
    pub direct_activate: bool,
    pub rule: Option<SaveRuleDocument>,
    pub candidates_for_etw: Vec<String>,
    pub explanations: Vec<String>,
}

/// Phase 1 统一识别引擎（L0 Ludusavi 知识库 -> L1 声明式 YAML 引擎插件漏斗）
pub struct RecognitionEngine {
    manifest: Arc<CompiledManifestIndex>,
    plugins: EnginePluginRegistry,
    resolver: Arc<dyn PathResolver>,
}

impl RecognitionEngine {
    pub fn new(
        manifest: Arc<CompiledManifestIndex>,
        plugins: EnginePluginRegistry,
        resolver: Arc<dyn PathResolver>,
    ) -> Self {
        Self {
            manifest,
            plugins,
            resolver,
        }
    }

    pub fn with_defaults(resolver: Arc<dyn PathResolver>) -> Result<Self, RuleEngineError> {
        let manifest = Arc::new(CompiledManifestIndex::from_embedded_seed()?);
        let plugins = EnginePluginRegistry::load_builtins()?;
        Ok(Self::new(manifest, plugins, resolver))
    }

    pub fn resolver(&self) -> &Arc<dyn PathResolver> {
        &self.resolver
    }

    pub fn manifest(&self) -> &Arc<CompiledManifestIndex> {
        &self.manifest
    }

    pub fn plugins(&self) -> &EnginePluginRegistry {
        &self.plugins
    }

    pub fn probe(&self, input: &GameProbeInput) -> Result<RecognitionOutcome, RuleEngineError> {
        let exe_abs = input.install_root.join(&input.executable_rel);
        let pe = extract_pe_version_info(&exe_abs);

        let (steam_app_id, gog_id) = parse_platform_ids(input);

        let mut candidate_titles = Vec::new();
        if let Some(name) = &input.display_name {
            candidate_titles.push(name.clone());
        }
        if let Some(pe_info) = &pe {
            if let Some(prod) = &pe_info.product_name {
                candidate_titles.push(prod.clone());
            }
        }
        if let Some(dir_name) = input.install_root.file_name().and_then(|s| s.to_str()) {
            candidate_titles.push(dir_name.to_string());
        }

        // Tier 0: Ludusavi Manifest
        let manifest_query = ManifestMatchQuery {
            game_id: &input.game_id,
            install_root: &input.install_root,
            steam_app_id,
            gog_id,
            candidate_titles,
        };
        if let Some(mut hit) =
            match_manifest(&self.manifest, self.resolver.as_ref(), &manifest_query)?
        {
            let mut explanations = vec![hit.explanation];
            let portable = discover_portable_relative_scopes(&input.install_root);
            if !portable.scopes.is_empty() {
                let added = merge_unique_scopes(&mut hit.rule, portable.scopes);
                if !added.is_empty() {
                    let note = format!("已补充游戏目录相对存档路径：{}", added.join(", "));
                    hit.rule.notes.push(note.clone());
                    explanations.push(note);
                }
            }
            return Ok(RecognitionOutcome {
                tier: RecognitionTier::L0Manifest,
                confidence: hit.confidence,
                direct_activate: hit.confidence >= 85,
                rule: Some(hit.rule),
                candidates_for_etw: Vec::new(),
                explanations,
            });
        }

        // Tier 1: L1 YAML Engine & Emulator Plugins（同步合并游戏目录下真实存在的相对路径存档）
        let portable = discover_portable_relative_scopes(&input.install_root);
        if let Some(mut hit) = self.plugins.match_directory(
            &input.game_id,
            &input.install_root,
            &input.executable_rel,
            self.resolver.as_ref(),
        )? {
            let mut explanations = vec![hit.explanation];
            let mut confidence = hit.confidence;
            let mut direct_activate = hit.direct_activate;
            if !portable.scopes.is_empty() {
                let added = merge_unique_scopes(&mut hit.rule, portable.scopes);
                if !added.is_empty() {
                    let note = format!("已自动纳入游戏目录相对存档路径：{}", added.join(", "));
                    hit.rule.notes.push(note.clone());
                    explanations.push(note);
                    confidence = confidence.max(90);
                    direct_activate = true;
                }
            }
            return Ok(RecognitionOutcome {
                tier: RecognitionTier::L1EnginePlugin,
                confidence,
                direct_activate,
                rule: Some(hit.rule),
                candidates_for_etw: hit.hint_roots,
                explanations,
            });
        }

        // Tier 1.5: 通用便携相对存档目录/根存档直通（覆盖非主流引擎的 <gameRoot>/save、SteamData、Tyrano 等）
        if !portable.scopes.is_empty() {
            let confidence = if portable.has_confirmed_save_files {
                88
            } else {
                85
            };
            let explanation = format!(
                "检测到游戏目录相对存档路径（{}），已自动直通保护",
                portable.matched_templates.join(", ")
            );
            let rule = SaveRuleDocument {
                schema_version: RULE_SCHEMA_VERSION,
                game_id: input.game_id.clone(),
                source: RuleSource::EnginePlugin,
                confidence,
                steam_id_format: None,
                scopes: portable.scopes,
                notes: vec![explanation.clone()],
            };
            return Ok(RecognitionOutcome {
                tier: RecognitionTier::L1EnginePlugin,
                confidence,
                direct_activate: true,
                rule: Some(rule),
                candidates_for_etw: Vec::new(),
                explanations: vec![explanation],
            });
        }

        Ok(RecognitionOutcome {
            tier: RecognitionTier::Unresolved,
            confidence: 0,
            direct_activate: false,
            rule: None,
            candidates_for_etw: Vec::new(),
            explanations: vec!["L0/L1 未直接命中，将在首次游玩时由 L2 实时 ETW 自动学习".to_string()],
        })
    }
}

fn parse_platform_ids(input: &GameProbeInput) -> (Option<u32>, Option<u64>) {
    let mut steam_id = None;
    let mut gog_id = None;
    match input.platform_source {
        PlatformSource::Steam => {
            steam_id = input
                .platform_app_id
                .as_deref()
                .and_then(|s| s.trim().parse::<u32>().ok());
        }
        PlatformSource::Gog => {
            gog_id = input
                .platform_app_id
                .as_deref()
                .and_then(|s| s.trim().parse::<u64>().ok());
        }
        _ => {}
    }
    // 即使以 Local 方式添加，如果目录内带 steam_appid.txt 也自动提取供 L0 命中
    if steam_id.is_none() {
        for candidate in [
            input.install_root.join("steam_appid.txt"),
            input.install_root.join("steam_settings").join("steam_appid.txt"),
        ] {
            if let Ok(text) = std::fs::read_to_string(&candidate) {
                if let Some(parsed) = text
                    .lines()
                    .map(str::trim)
                    .find_map(|l| l.parse::<u32>().ok())
                {
                    steam_id = Some(parsed);
                    break;
                }
            }
        }
    }
    (steam_id, gog_id)
}
