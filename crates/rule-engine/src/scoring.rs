use crate::model::{
    FileScopePolicy, FileScopeRule, RegistryScopeRule, RuleSource, SaveRuleDocument, ScopeRule,
    SteamIdFormat, DEFAULT_MAX_FILE_BYTES, DEFAULT_MAX_FILE_COUNT, RULE_SCHEMA_VERSION,
};
use crate::path_vars::PathResolver;
use gamesaver_ipc_proto::{
    FileSemanticOp, NormalizedFileEvent, NormalizedRegistryEvent, RegistrySemanticOp,
};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

const BOOT_PHASE_MAX_MS: i64 = 45_000;
const SHORT_SESSION_MS: i64 = 20_000;
const BURST_GAP_MS: i64 = 3_000;
const MULTI_SAVE_GAP_MS: i64 = 15_000;
const EXIT_FLUSH_WINDOW_MS: i64 = 10_000;
const MAX_REGULAR_SAVE_BYTES: u64 = 200 * 1024 * 1024;

const NOISE_DIR_SEGMENTS: &[&str] = &[
    "shadercache",
    "gpucache",
    "code cache",
    "dawncache",
    "crashpad",
    "crashdumps",
    "logs",
    "temp",
    "tmp",
    "cache",
    "caches",
    "analytics",
    "dxcache",
    "d3dscache",
    "nv_cache",
    "glcache",
    "telemetry",
    "webcache",
    "blob_storage",
    "service worker",
    "il2cpp",
];

const NOISE_EXTENSIONS: &[&str] = &[
    "log", "dmp", "mdmp", "tmp", "lock", "lck", "pid", "pak", "dll", "exe", "mp4", "bik", "webm",
    "mkv", "avi", "wav", "ogg", "mp3", "pdb", "etl",
];

const TXT_NOISE_STEM_HINTS: &[&str] = &[
    "log", "debug", "error", "crash", "trace", "output", "console", "stdout", "stderr", "telemetry",
];

const SAVE_DIR_HINTS: &[&str] = &[
    "save",
    "saves",
    "savedata",
    "saveddata",
    "savegames",
    "savegame",
    "gamesave",
    "gamesaves",
    "profile",
    "profiles",
    "slot",
    "slots",
    "remote",
    "userdata",
    "user_data",
    "steamdata",
    "steam_data",
    "naninoveldata",
    "utage",
    "saveotoless",
];

const STRONG_SAVE_EXTENSIONS: &[&str] = &[
    "sav", "save", "savedata", "rpgsave", "rmmzsave", "es3", "nson", "sl2", "ksd", "kdt", "sol",
    "gsv", "rvdata2", "rvdata", "rxdata", "rsv", "sav2", "slot", "savefile", "bkp", "dat",
];

const CONFIG_ONLY_FILENAMES: &[&str] = &[
    "settings.ini",
    "config.json",
    "config.ini",
    "graphics.cfg",
    "graphicsconfig.xml",
    "options.xml",
    "options.ini",
    "video.cfg",
    "keybinds.json",
];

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

    // 3. SharedRootGuard：把 ConfirmedSave 聚合成安全、防扩张的 ScopeRule
    let (mut scopes, shared_root_downgrades) =
        build_guarded_file_scopes(&file_evaluations);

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
            raw.min(84) // 触发共享根降级时强制保留一次人工确认提示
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

#[allow(clippy::too_many_arguments)]
fn evaluate_file_candidate(
    dos_path: &str,
    template_path: &str,
    events: &[&NormalizedFileEvent],
    started_at_ms: i64,
    t_warm: i64,
    ended_at_ms: i64,
    prior_lower: &[String],
    slot_re: &Regex,
) -> EvaluatedPath {
    let mut factors = Vec::new();
    let mut score: i32 = 0;
    let path_obj = Path::new(dos_path);
    let tpl_norm = template_path.replace('\\', "/");
    let tpl_lower = tpl_norm.to_ascii_lowercase();

    // --- 硬否决 1：噪声目录黑名单 ---
    if let Some(dir_seg) = first_noise_dir_segment(&tpl_lower) {
        factors.push(ScoreFactor {
            code: "noise_dir_veto".to_string(),
            delta: -100,
            reason: format!("命中系统/引擎噪声目录 `{dir_seg}`，直接过滤"),
        });
        return EvaluatedPath {
            dos_path: dos_path.to_string(),
            template_path: tpl_norm,
            score: -100,
            verdict: CandidateVerdict::Noise,
            factors,
        };
    }

    // --- 硬否决 2：系统路径黑名单 ---
    if tpl_lower.contains(":/windows/") || tpl_lower.starts_with("<winprogramdata>/microsoft/") {
        factors.push(ScoreFactor {
            code: "system_dir_veto".to_string(),
            delta: -100,
            reason: "位于 Windows 系统受保护目录，直接过滤".to_string(),
        });
        return EvaluatedPath {
            dos_path: dos_path.to_string(),
            template_path: tpl_norm,
            score: -100,
            verdict: CandidateVerdict::Noise,
            factors,
        };
    }

    // --- 硬否决 3：噪声扩展名与日志 .txt ---
    let file_name = path_obj
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let stem = path_obj
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let ext = path_obj
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    if NOISE_EXTENSIONS.contains(&ext.as_str())
        || (ext == "txt" && TXT_NOISE_STEM_HINTS.iter().any(|h| stem.contains(h)))
    {
        factors.push(ScoreFactor {
            code: "noise_ext_veto".to_string(),
            delta: -100,
            reason: format!("命中日志/临时/媒体噪声文件类型 `{file_name}`"),
        });
        return EvaluatedPath {
            dos_path: dos_path.to_string(),
            template_path: tpl_norm,
            score: -100,
            verdict: CandidateVerdict::Noise,
            factors,
        };
    }

    // --- 硬否决 4：0 字节空文件与 512B 魔数/超大流式文件探针 ---
    let total_event_bytes: u64 = events.iter().map(|e| e.write_bytes).sum();
    let disk_meta = std::fs::metadata(path_obj).ok();
    let effective_size = disk_meta.as_ref().map(|m| m.len()).unwrap_or(total_event_bytes);

    if effective_size == 0 {
        factors.push(ScoreFactor {
            code: "zero_byte_veto".to_string(),
            delta: -100,
            reason: "0 字节空文件，直接过滤".to_string(),
        });
        return EvaluatedPath {
            dos_path: dos_path.to_string(),
            template_path: tpl_norm,
            score: -100,
            verdict: CandidateVerdict::Noise,
            factors,
        };
    }

    let is_emu_memcard = matches!(ext.as_str(), "mcr" | "ps2" | "mcd" | "srm");
    if effective_size > MAX_REGULAR_SAVE_BYTES && !is_emu_memcard {
        factors.push(ScoreFactor {
            code: "binary_header_veto".to_string(),
            delta: -100,
            reason: format!("单文件超过 200 MiB（{effective_size} B），疑似录屏/缓存包"),
        });
        return EvaluatedPath {
            dos_path: dos_path.to_string(),
            template_path: tpl_norm,
            score: -100,
            verdict: CandidateVerdict::Noise,
            factors,
        };
    }

    if let Some(probe) = probe_file_header(path_obj) {
        if probe.is_vetoed_binary {
            factors.push(ScoreFactor {
                code: "binary_header_veto".to_string(),
                delta: -100,
                reason: format!("魔数探针命中非存档二进制（{}）", probe.label),
            });
            return EvaluatedPath {
                dos_path: dos_path.to_string(),
                template_path: tpl_norm,
                score: -100,
                verdict: CandidateVerdict::Noise,
                factors,
            };
        }
        if probe.is_structured_payload && (16..=64 * 1024 * 1024).contains(&effective_size) {
            score += 10;
            factors.push(ScoreFactor {
                code: "structured_payload".to_string(),
                delta: 10,
                reason: format!("文件内容符合结构化存档特征（{}）", probe.label),
            });
        }
    }

    // --- 维度 1：IO 行为与时间轴基线剥离 ---
    let has_atomic_replace = events
        .iter()
        .any(|e| e.op == FileSemanticOp::AtomicReplace);
    if has_atomic_replace {
        score += 35;
        factors.push(ScoreFactor {
            code: "atomic_replace".to_string(),
            delta: 35,
            reason: "观测到原子替换事务 (.tmp → 目标文件)".to_string(),
        });
    }

    let has_rmw = events.iter().any(|e| e.was_read_before_write);
    if has_rmw && events.len() < 20 {
        score += 25;
        factors.push(ScoreFactor {
            code: "read_modify_write".to_string(),
            delta: 25,
            reason: "观测到先读后改写回（典型读档后保存）".to_string(),
        });
    }

    // 聚簇时间窗脉冲
    let bursts = cluster_bursts(events);
    let boot_events = events
        .iter()
        .filter(|e| e.ts_ms >= started_at_ms && e.ts_ms <= t_warm)
        .count();
    let active_bursts: Vec<(i64, i64)> = bursts
        .iter()
        .copied()
        .filter(|(_, end_ts)| *end_ts > t_warm)
        .collect();

    if t_warm > started_at_ms && active_bursts.is_empty() {
        score -= 25;
        factors.push(ScoreFactor {
            code: "boot_only_penalty".to_string(),
            delta: -25,
            reason: "仅在游戏启动初始化阶段写入，稳定游玩期零更新".to_string(),
        });
        if boot_events >= 20 {
            score -= 40;
            factors.push(ScoreFactor {
                code: "high_freq_log_penalty".to_string(),
                delta: -40,
                reason: "启动期连续高频追加写入（≥20 次），疑似初始化日志".to_string(),
            });
        }
    } else if !active_bursts.is_empty() {
        score += 20;
        factors.push(ScoreFactor {
            code: "active_phase_burst".to_string(),
            delta: 20,
            reason: "在稳定游玩期发生突发保存脉冲".to_string(),
        });

        let has_spaced_multi = active_bursts
            .windows(2)
            .any(|w| w[1].0 - w[0].1 >= MULTI_SAVE_GAP_MS);
        if has_spaced_multi {
            score += 25;
            factors.push(ScoreFactor {
                code: "multi_save_update".to_string(),
                delta: 25,
                reason: "游玩期间跨时段（>15s）多次覆写同一文件".to_string(),
            });
        }
    }

    if let Some(last) = events.last() {
        if ended_at_ms >= last.ts_ms && (ended_at_ms - last.ts_ms) <= EXIT_FLUSH_WINDOW_MS {
            score += 15;
            factors.push(ScoreFactor {
                code: "exit_flush_write".to_string(),
                delta: 15,
                reason: "游戏退出前 10 秒内落盘（退出自动保存特征）".to_string(),
            });
        }
    }

    // --- 维度 2：路径先验与容器语义 ---
    if prior_lower
        .iter()
        .any(|hint| tpl_lower.starts_with(&format!("{hint}/")) || tpl_lower == *hint)
    {
        score += 30;
        factors.push(ScoreFactor {
            code: "l1_prior_hint".to_string(),
            delta: 30,
            reason: "命中 L0/L1 引擎先验候选目录".to_string(),
        });
    }

    let parent_segments: Vec<&str> = tpl_lower
        .rsplit_once('/')
        .map(|(dir, _)| dir.split('/').collect())
        .unwrap_or_default();
    if parent_segments
        .iter()
        .any(|seg| SAVE_DIR_HINTS.contains(seg))
    {
        score += 20;
        factors.push(ScoreFactor {
            code: "save_dir_hint".to_string(),
            delta: 20,
            reason: "位于常见存档语义子目录中".to_string(),
        });
    }

    // --- 维度 3：命名与后缀特征 ---
    if STRONG_SAVE_EXTENSIONS.contains(&ext.as_str()) {
        score += 15;
        factors.push(ScoreFactor {
            code: "strong_save_ext".to_string(),
            delta: 15,
            reason: format!("命中强存档扩展名 `.{ext}`"),
        });
    }
    if slot_re.is_match(&stem) {
        score += 15;
        factors.push(ScoreFactor {
            code: "slot_pattern_name".to_string(),
            delta: 15,
            reason: format!("文件名 `{file_name}` 符合存档槽位命名规律"),
        });
    }

    // 纯配置惩罚
    let is_config_only_name = CONFIG_ONLY_FILENAMES.contains(&file_name.as_str());
    if is_config_only_name {
        score -= 15;
        factors.push(ScoreFactor {
            code: "config_only_hint".to_string(),
            delta: -15,
            reason: format!("文件名 `{file_name}` 更偏向纯设置/画质配置"),
        });
    }

    let clamped = score.clamp(-100, 100);
    let verdict = if is_config_only_name && clamped < 50 {
        CandidateVerdict::ConfigOnly
    } else if clamped >= 50 {
        CandidateVerdict::ConfirmedSave
    } else if clamped >= 25 {
        CandidateVerdict::Suspected
    } else {
        CandidateVerdict::Noise
    };

    EvaluatedPath {
        dos_path: dos_path.to_string(),
        template_path: tpl_norm,
        score: clamped,
        verdict,
        factors,
    }
}

fn evaluate_registry_candidate(
    template_key_path: &str,
    values: Vec<String>,
) -> EvaluatedRegistryKey {
    let mut factors = Vec::new();
    let gameplay_values: Vec<&String> = values
        .iter()
        .filter(|v| !is_display_only_reg_value(v))
        .collect();

    if gameplay_values.is_empty() {
        factors.push(ScoreFactor {
            code: "reg_display_only".to_string(),
            delta: -10,
            reason: "仅修改屏幕分辨率/窗口位置等纯显示配置键".to_string(),
        });
        return EvaluatedRegistryKey {
            template_key_path: template_key_path.to_string(),
            values,
            score: 10,
            verdict: CandidateVerdict::ConfigOnly,
            factors,
        };
    }

    let score = 60 + (gameplay_values.len().min(6) as i32) * 5;
    factors.push(ScoreFactor {
        code: "reg_gameplay_values".to_string(),
        delta: score,
        reason: format!(
            "游戏自有 HKCU 子键下写入 {} 个非显示类进度/数据键值",
            gameplay_values.len()
        ),
    });

    EvaluatedRegistryKey {
        template_key_path: template_key_path.to_string(),
        values,
        score: score.min(95),
        verdict: CandidateVerdict::ConfirmedSave,
        factors,
    }
}

fn is_display_only_reg_value(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("screenmanager ")
        || lower.starts_with("unityselectmonitor")
        || lower.starts_with("unity.cloud_userid")
        || lower.starts_with("unity.player_session_")
        || lower.starts_with("unitygraphicsquality")
        || lower.contains("windowpos")
}

/// SharedRootGuard：严禁将多游戏共享根目录升级为全目录递归保护，散落顶层文件一律强制 ExplicitFiles
fn build_guarded_file_scopes(evals: &[EvaluatedPath]) -> (Vec<ScopeRule>, Vec<String>) {
    let mut by_parent: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for ev in evals {
        if ev.verdict != CandidateVerdict::ConfirmedSave {
            continue;
        }
        let norm = ev.template_path.replace('\\', "/");
        if let Some((parent, file_name)) = norm.rsplit_once('/') {
            if !parent.is_empty() && !file_name.is_empty() {
                by_parent
                    .entry(parent.to_string())
                    .or_default()
                    .push(file_name.to_string());
            }
        }
    }

    let mut scopes = Vec::new();
    let mut downgrades = Vec::new();

    for (idx, (parent, mut files)) in (1usize..).zip(by_parent) {
        files.sort();
        files.dedup();
        let parent_lower = parent.to_ascii_lowercase();
        if is_shared_non_expandable_root(&parent_lower) {
            downgrades.push(parent.clone());
            scopes.push(ScopeRule::File(FileScopeRule {
                id: format!("etw-explicit-{idx}"),
                root: parent,
                policy: FileScopePolicy::ExplicitFiles,
                include: files,
                exclude: default_etw_excludes(),
                max_file_bytes: DEFAULT_MAX_FILE_BYTES,
                max_file_count: DEFAULT_MAX_FILE_COUNT,
            }));
        } else {
            scopes.push(ScopeRule::File(FileScopeRule {
                id: format!("etw-scope-{idx}"),
                root: parent,
                policy: FileScopePolicy::WholeSubtree,
                include: Vec::new(),
                exclude: default_etw_excludes(),
                max_file_bytes: DEFAULT_MAX_FILE_BYTES,
                max_file_count: DEFAULT_MAX_FILE_COUNT,
            }));
        }
    }

    (scopes, downgrades)
}

pub fn is_shared_non_expandable_root(template_dir_lower: &str) -> bool {
    let trimmed = template_dir_lower.trim_end_matches('/');
    if SHARED_NON_EXPANDABLE_ROOTS.contains(&trimmed) {
        return true;
    }
    // 也挡住裸盘符根（如 `c:` / `d:`）与裸 `<winAppData>/GSE Saves` 父类
    trimmed.len() <= 2 && trimmed.ends_with(':')
}

fn default_etw_excludes() -> Vec<String> {
    vec![
        "**/*.log".to_string(),
        "**/*.tmp".to_string(),
        "**/*.dmp".to_string(),
        "**/Crashpad/**".to_string(),
        "**/ShaderCache/**".to_string(),
        "**/GPUCache/**".to_string(),
        "**/Code Cache/**".to_string(),
        "**/Logs/**".to_string(),
        "**/Analytics/**".to_string(),
    ]
}

fn cluster_bursts(events: &[&NormalizedFileEvent]) -> Vec<(i64, i64)> {
    let mut bursts: Vec<(i64, i64)> = Vec::new();
    for ev in events {
        if let Some(last) = bursts.last_mut() {
            if ev.ts_ms - last.1 <= BURST_GAP_MS {
                last.1 = ev.ts_ms;
                continue;
            }
        }
        bursts.push((ev.ts_ms, ev.ts_ms));
    }
    bursts
}

fn first_noise_dir_segment(tpl_lower: &str) -> Option<&'static str> {
    let dir_part = tpl_lower.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
    for seg in dir_part.split('/') {
        for noise in NOISE_DIR_SEGMENTS {
            if seg == *noise {
                return Some(noise);
            }
        }
    }
    None
}

struct HeaderProbeResult {
    is_vetoed_binary: bool,
    is_structured_payload: bool,
    label: &'static str,
}

fn probe_file_header(path: &Path) -> Option<HeaderProbeResult> {
    let mut file = File::open(path).ok()?;
    let mut buf = [0u8; 512];
    let n = file.read(&mut buf).ok()?;
    if n == 0 {
        return None;
    }
    let slice = &buf[..n];

    // 否决：Windows PE 可执行文件
    if n >= 64 && &slice[0..2] == b"MZ" {
        let pe_off = u32::from_le_bytes(slice[60..64].try_into().ok()?) as usize;
        if pe_off + 4 <= n && &slice[pe_off..pe_off + 4] == b"PE\0\0" {
            return Some(HeaderProbeResult {
                is_vetoed_binary: true,
                is_structured_payload: false,
                label: "PE executable",
            });
        }
    }
    // 否决：DXBC / SPIR-V 着色器
    if n >= 4 && (&slice[0..4] == b"DXBC" || slice[0..4] == [0x03, 0x02, 0x23, 0x07]) {
        return Some(HeaderProbeResult {
            is_vetoed_binary: true,
            is_structured_payload: false,
            label: "GPU Shader",
        });
    }
    // 否决：视频流容器
    if (n >= 12 && &slice[4..8] == b"ftyp") || (n >= 4 && &slice[0..4] == b"BIKi") {
        return Some(HeaderProbeResult {
            is_vetoed_binary: true,
            is_structured_payload: false,
            label: "Video Media",
        });
    }

    // 正向：常见结构化/压缩存档魔数
    if n >= 2 && (slice[0..2] == [0x1f, 0x8b] || slice[0..2] == [0x78, 0x9c] || slice[0..2] == [0x78, 0xda]) {
        return Some(HeaderProbeResult {
            is_vetoed_binary: false,
            is_structured_payload: true,
            label: "Gzip/Zlib 压缩存档",
        });
    }
    if n >= 4 && slice[0..4] == [0x28, 0xb5, 0x2f, 0xfd] {
        return Some(HeaderProbeResult {
            is_vetoed_binary: false,
            is_structured_payload: true,
            label: "Zstd 压缩存档",
        });
    }
    if n >= 16 && &slice[0..16] == b"SQLite format 3\0" {
        return Some(HeaderProbeResult {
            is_vetoed_binary: false,
            is_structured_payload: true,
            label: "SQLite 存档库",
        });
    }

    let trimmed = slice
        .iter()
        .copied()
        .skip_while(|b| b.is_ascii_whitespace())
        .collect::<Vec<_>>();
    if trimmed.starts_with(b"{") || trimmed.starts_with(b"[") {
        return Some(HeaderProbeResult {
            is_vetoed_binary: false,
            is_structured_payload: true,
            label: "JSON 结构化数据",
        });
    }
    if trimmed.starts_with(b"<") {
        return Some(HeaderProbeResult {
            is_vetoed_binary: false,
            is_structured_payload: true,
            label: "XML 结构化数据",
        });
    }

    Some(HeaderProbeResult {
        is_vetoed_binary: false,
        is_structured_payload: true,
        label: "常规二进制载荷",
    })
}
