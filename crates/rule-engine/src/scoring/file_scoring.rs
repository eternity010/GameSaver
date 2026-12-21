use super::{is_shared_non_expandable_root, CandidateVerdict, EvaluatedPath, ScoreFactor};
use crate::model::{
    FileScopePolicy, FileScopeRule, ScopeRule, DEFAULT_MAX_FILE_BYTES, DEFAULT_MAX_FILE_COUNT,
};
use gamesaver_ipc_proto::{FileSemanticOp, NormalizedFileEvent};
use regex::Regex;
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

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

const POISON_BINARY_EXTS: &[&str] = &[
    "exe", "dll", "so", "dylib", "pak", "pck", "xp3", "unity3d", "assets", "ress", "resource",
    "bundle", "asar", "msi",
];

/// 按词元边界匹配的 `.txt` 日志文件名特征（避免误杀 `dialog.txt`/`prologue.txt`/`catalog.txt`）
const TXT_NOISE_TOKENS: &[&str] = &[
    "log", "logs", "gamelog", "playerlog", "outputlog", "debug", "error", "crash", "trace",
    "output", "console", "stdout", "stderr", "telemetry",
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

#[allow(clippy::too_many_arguments)]
pub(super) fn evaluate_file_candidate(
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
        return noise_eval(dos_path, tpl_norm, factors);
    }

    // --- 硬否决 2：系统路径黑名单 ---
    if tpl_lower.contains(":/windows/") || tpl_lower.starts_with("<winprogramdata>/microsoft/") {
        factors.push(ScoreFactor {
            code: "system_dir_veto".to_string(),
            delta: -100,
            reason: "位于 Windows 系统受保护目录，直接过滤".to_string(),
        });
        return noise_eval(dos_path, tpl_norm, factors);
    }

    // --- 硬否决 3：噪声扩展名与日志 .txt（严格词元边界匹配，不误杀 dialog/prologue/catalog） ---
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

    if NOISE_EXTENSIONS.contains(&ext.as_str()) || (ext == "txt" && is_noise_txt_stem(&stem)) {
        factors.push(ScoreFactor {
            code: "noise_ext_veto".to_string(),
            delta: -100,
            reason: format!("命中日志/临时/媒体噪声文件类型 `{file_name}`"),
        });
        return noise_eval(dos_path, tpl_norm, factors);
    }

    // --- 硬否决 4：0 字节空文件与 512B 魔数/超大流式文件探针 ---
    let total_event_bytes: u64 = events.iter().map(|e| e.write_bytes).sum();
    let disk_meta = fs::metadata(path_obj).ok();
    let effective_size = disk_meta
        .as_ref()
        .map(|m| m.len())
        .unwrap_or(total_event_bytes);

    if effective_size == 0 {
        factors.push(ScoreFactor {
            code: "zero_byte_veto".to_string(),
            delta: -100,
            reason: "0 字节空文件，直接过滤".to_string(),
        });
        return noise_eval(dos_path, tpl_norm, factors);
    }

    let is_emu_memcard = matches!(ext.as_str(), "mcr" | "ps2" | "mcd" | "srm");
    if effective_size > MAX_REGULAR_SAVE_BYTES && !is_emu_memcard {
        factors.push(ScoreFactor {
            code: "binary_header_veto".to_string(),
            delta: -100,
            reason: format!("单文件超过 200 MiB（{effective_size} B），疑似录屏/缓存包"),
        });
        return noise_eval(dos_path, tpl_norm, factors);
    }

    if let Some(probe) = probe_file_header(path_obj) {
        if probe.is_vetoed_binary {
            factors.push(ScoreFactor {
                code: "binary_header_veto".to_string(),
                delta: -100,
                reason: format!("魔数探针命中非存档二进制（{}）", probe.label),
            });
            return noise_eval(dos_path, tpl_norm, factors);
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
    if events.iter().any(|e| e.op == FileSemanticOp::AtomicReplace) {
        score += 35;
        factors.push(ScoreFactor {
            code: "atomic_replace".to_string(),
            delta: 35,
            reason: "观测到原子替换事务 (.tmp → 目标文件)".to_string(),
        });
    }

    if events.iter().any(|e| e.was_read_before_write) && events.len() < 20 {
        score += 25;
        factors.push(ScoreFactor {
            code: "read_modify_write".to_string(),
            delta: 25,
            reason: "观测到先读后改写回（典型读档后保存）".to_string(),
        });
    }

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

        if active_bursts
            .windows(2)
            .any(|w| w[1].0 - w[0].1 >= MULTI_SAVE_GAP_MS)
        {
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
    if parent_segments.iter().any(|seg| SAVE_DIR_HINTS.contains(seg)) {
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

/// SharedRootGuard + `<gameRoot>` 子目录二进制防毒：
/// 严禁把共享根目录或含游戏二进制/资产包的 `<gameRoot>/<subdir>` 升级为 `WholeSubtree`。
pub(super) fn build_guarded_file_scopes(
    evals: &[EvaluatedPath],
    install_root: &Path,
) -> (Vec<ScopeRule>, Vec<String>) {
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
        let poisoned_gameroot_subdir =
            is_poisoned_gameroot_subdir(&parent, install_root);
        if is_shared_non_expandable_root(&parent_lower) || poisoned_gameroot_subdir {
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

fn is_poisoned_gameroot_subdir(parent_tpl: &str, install_root: &Path) -> bool {
    let Some(rel) = parent_tpl
        .strip_prefix("<gameRoot>/")
        .or_else(|| parent_tpl.strip_prefix("<gameroot>/"))
    else {
        return false;
    };
    let dir = install_root.join(rel.replace('/', std::path::MAIN_SEPARATOR_STR));
    let Ok(entries) = fs::read_dir(&dir) else {
        return false;
    };
    for entry in entries.flatten().take(256) {
        if !entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
            continue;
        }
        if let Some(ext) = entry.path().extension().and_then(|e| e.to_str()) {
            let ext_lower = ext.to_ascii_lowercase();
            if POISON_BINARY_EXTS.contains(&ext_lower.as_str()) {
                return true;
            }
        }
    }
    false
}

fn is_noise_txt_stem(stem_lower: &str) -> bool {
    if stem_lower.starts_with("gamelog")
        || stem_lower.starts_with("player_log")
        || stem_lower.starts_with("output_log")
        || stem_lower.starts_with("crash")
    {
        return true;
    }
    stem_lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|tok| !tok.is_empty())
        .any(|tok| TXT_NOISE_TOKENS.contains(&tok))
}

fn noise_eval(dos_path: &str, template_path: String, factors: Vec<ScoreFactor>) -> EvaluatedPath {
    EvaluatedPath {
        dos_path: dos_path.to_string(),
        template_path,
        score: -100,
        verdict: CandidateVerdict::Noise,
        factors,
    }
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
    if n >= 4 && (&slice[0..4] == b"DXBC" || slice[0..4] == [0x03, 0x02, 0x23, 0x07]) {
        return Some(HeaderProbeResult {
            is_vetoed_binary: true,
            is_structured_payload: false,
            label: "GPU Shader",
        });
    }
    if (n >= 12 && &slice[4..8] == b"ftyp") || (n >= 4 && &slice[0..4] == b"BIKi") {
        return Some(HeaderProbeResult {
            is_vetoed_binary: true,
            is_structured_payload: false,
            label: "Video Media",
        });
    }

    // 仅对明确匹配已知压缩/数据库/结构化文本魔数的载荷给予 +10 加分，避免未知二进制无条件加分
    if n >= 2
        && (slice[0..2] == [0x1f, 0x8b]
            || slice[0..2] == [0x78, 0x9c]
            || slice[0..2] == [0x78, 0xda])
    {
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
        is_structured_payload: false,
        label: "常规二进制载荷",
    })
}
