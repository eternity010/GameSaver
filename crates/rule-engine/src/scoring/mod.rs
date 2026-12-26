mod file_scoring;
mod noise_filters;
mod registry_scoring;

use crate::model::{
    RegistryScopeRule, RuleSource, SaveRuleDocument, ScopeRule, SteamIdFormat, RULE_SCHEMA_VERSION,
};
use crate::path_vars::PathResolver;
use file_scoring::{build_guarded_file_scopes, evaluate_file_candidate};
use gamesaver_ipc_proto::{
    FileSemanticOp, NormalizedFileEvent, NormalizedRegistryEvent, RegistrySemanticOp,
};
use regex::Regex;
use registry_scoring::evaluate_registry_candidate;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

const BOOT_PHASE_MAX_MS: i64 = 45_000;
const SHORT_SESSION_MS: i64 = 20_000;

const SHARED_NON_EXPANDABLE_ROOTS: &[&str] = &[
    "<gameroot>",
    "<winappdata>",
    "<winlocalappdata>",
    "<winlocalappdatalow>",
    "<windocuments>",
    "<windocuments>/my games",
    "<winpublicdocuments>",
    "<winsavedgames>",
    "<winprogramdata>",
    "<steamuserdata>",
    "<steamuserdata>/<steamid>",
    "<winappdata>/gse saves",
    "<winappdata>/goldberg steamemu saves",
    "<winpublicdocuments>/steam",
    "<winpublicdocuments>/steam/codex",
    "<winpublicdocuments>/steam/rune",
];

#[derive(Debug, Clone)]
pub struct LearningTraceSession {
    pub game_id: String,
    pub install_root: PathBuf,
    pub started_at_ms: i64,
    pub ended_at_ms: i64,
    pub prior_hint_roots: Vec<String>,
    pub file_events: Vec<NormalizedFileEvent>,
    pub registry_events: Vec<NormalizedRegistryEvent>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CandidateVerdict {
    ConfirmedSave,
    Suspected,
    ConfigOnly,
    Noise,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScoreFactor {
    pub code: String,
    pub delta: i32,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvaluatedPath {
    pub dos_path: String,
    pub template_path: String,
    pub score: i32,
    pub verdict: CandidateVerdict,
    pub factors: Vec<ScoreFactor>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvaluatedRegistryKey {
    pub template_key_path: String,
    pub values: Vec<String>,
    pub score: i32,
    pub verdict: CandidateVerdict,
    pub factors: Vec<ScoreFactor>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScoredRuleProposal {
    pub suggested_rule: SaveRuleDocument,
    pub overall_confidence: u8,
    pub file_evaluations: Vec<EvaluatedPath>,
    pub registry_evaluations: Vec<EvaluatedRegistryKey>,
    pub filtered_noise_count: usize,
    pub shared_root_downgrades: Vec<String>,
}

/// L3 纯确定性多维行为打分引擎（零 AI 依赖、毫秒级执行、支持离线回放验证）
pub fn score_learning_session(
    session: &LearningTraceSession,
    resolver: &dyn PathResolver,
) -> ScoredRuleProposal {
    let duration_ms = (session.ended_at_ms - session.started_at_ms).max(0);
    let t_warm = if duration_ms < SHORT_SESSION_MS {
        session.started_at_ms
    } else {
        session.started_at_ms + BOOT_PHASE_MAX_MS.min((duration_ms as f64 * 0.35) as i64)
    };

    let prior_lower: Vec<String> = session
        .prior_hint_roots
        .iter()
        .map(|s| s.replace('\\', "/").trim_end_matches('/').to_ascii_lowercase())
        .collect();

    let slot_re = Regex::new(
        r"(?i)^(auto|quick|slot|save|profile|system|global|data|user|game|chapter)[_\-]?\d*",
    )
    .expect("valid slot regex");

    // 1. 按规范化文件路径聚合事件
    let mut by_file: BTreeMap<String, Vec<&NormalizedFileEvent>> = BTreeMap::new();
    for ev in &session.file_events {
        if ev.op == FileSemanticOp::Delete {
            continue;
        }
        let key = ev.dos_path.replace('\\', "/").to_ascii_lowercase();
        by_file.entry(key).or_default().push(ev);
    }

    let mut file_evaluations = Vec::new();
    let mut filtered_noise_count = 0usize;
    let mut uses_steam_id = false;

    for events in by_file.values() {
        let mut sorted = events.clone();
        sorted.sort_by_key(|e| e.ts_ms);
        let dos_path = sorted.last().unwrap().dos_path.clone();
        let path_obj = Path::new(&dos_path);
        let tpl_cand = resolver.canonicalize_to_template(path_obj, &session.install_root);
        if tpl_cand.detected_steam_id.is_some() {
            uses_steam_id = true;
        }
        let template_path = tpl_cand.template;

        let eval = evaluate_file_candidate(
            &dos_path,
            &template_path,
            &sorted,
            session.started_at_ms,
            t_warm,
            session.ended_at_ms,
            &prior_lower,
            &slot_re,
        );
        if eval.verdict == CandidateVerdict::Noise {
            filtered_noise_count += 1;
        }
        file_evaluations.push(eval);
    }

    // 2. 按注册表键路径聚合事件
    let mut by_reg: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for ev in &session.registry_events {
        if ev.op == RegistrySemanticOp::DeleteValue {
            continue;
        }
        if resolver
            .resolve_registry_template(&ev.template_key_path)
            .is_err()
        {
            filtered_noise_count += 1;
            continue;
        }
        by_reg
            .entry(ev.template_key_path.clone())
            .or_default()
            .insert(ev.value_name.clone());
    }

    let mut registry_evaluations = Vec::new();
    for (key_path, val_set) in by_reg {
        let values: Vec<String> = val_set.into_iter().collect();
        let eval = evaluate_registry_candidate(&key_path, values);
        if eval.verdict == CandidateVerdict::Noise {
            filtered_noise_count += 1;
        }
        registry_evaluations.push(eval);
    }

    // 3. SharedRootGuard & 二进制防毒检查：把 ConfirmedSave 聚合成安全、防扩张的 ScopeRule
    let (mut scopes, shared_root_downgrades) =
        build_guarded_file_scopes(&file_evaluations, &session.install_root);

    let mut reg_idx = 1usize;
    for r in &registry_evaluations {
        if r.verdict == CandidateVerdict::ConfirmedSave {
            scopes.push(ScopeRule::Registry(RegistryScopeRule {
                id: format!("etw-reg-{reg_idx}"),
                root: r.template_key_path.clone(),
                include_values: Vec::new(),
                exclude_values: vec![
                    "Screenmanager *".to_string(),
                    "UnitySelectMonitor*".to_string(),
                    "unity.cloud_userid*".to_string(),
                    "unity.player_session*".to_string(),
                    "unity_connect.*".to_string(),
                ],
                exclude_subkeys: Vec::new(),
            }));
            reg_idx += 1;
        }
    }

    // 计算整体置信度（有确认存档取其最高/加权平均，无确认存档则取疑似项最高分并压低上限）
    let confirmed_scores: Vec<i32> = file_evaluations
        .iter()
        .filter(|e| e.verdict == CandidateVerdict::ConfirmedSave)
        .map(|e| e.score)
        .chain(
            registry_evaluations
                .iter()
                .filter(|r| r.verdict == CandidateVerdict::ConfirmedSave)
                .map(|r| r.score),
        )
        .collect();

    let overall_confidence = if !confirmed_scores.is_empty() {
        let max_s = *confirmed_scores.iter().max().unwrap_or(&50);
        let avg_s = confirmed_scores.iter().sum::<i32>() / (confirmed_scores.len() as i32);
        let raw = ((max_s * 6 + avg_s * 4) / 10).clamp(50, 98) as u8;
        if shared_root_downgrades.is_empty() {
            raw
        } else {
            raw.min(84)
        }
    } else {
        file_evaluations
            .iter()
            .filter(|e| e.verdict == CandidateVerdict::Suspected)
            .map(|e| e.score.clamp(0, 49) as u8)
            .max()
            .unwrap_or(0)
    };

    let mut notes = vec![format!(
        "L3 行为打分已自动过滤 {filtered_noise_count} 项系统/着色器/日志噪声"
    )];
    for dg in &shared_root_downgrades {
        notes.push(format!(
            "共享根保护已触发：对 `{dg}` 强制采用显式文件白名单模式，防止误吞其他文件"
        ));
    }

    let suggested_rule = SaveRuleDocument {
        schema_version: RULE_SCHEMA_VERSION,
        game_id: session.game_id.clone(),
        source: RuleSource::EtwLearned,
        confidence: overall_confidence,
        steam_id_format: if uses_steam_id {
            Some(SteamIdFormat::Steam64)
        } else {
            None
        },
        scopes,
        notes,
    };

    ScoredRuleProposal {
        suggested_rule,
        overall_confidence,
        file_evaluations,
        registry_evaluations,
        filtered_noise_count,
        shared_root_downgrades,
    }
}

pub fn is_shared_non_expandable_root(template_dir_lower: &str) -> bool {
    let trimmed = template_dir_lower.trim_end_matches('/');
    if SHARED_NON_EXPANDABLE_ROOTS.contains(&trimmed) {
        return true;
    }
    if trimmed.ends_with("/user data") || trimmed.ends_with("/user data/default") {
        return true;
    }
    trimmed.len() <= 2 && trimmed.ends_with(':')
}
