//! 本地游戏引擎与平台模拟器指纹识别。
//!
//! 职责刻意收窄为「零权限、确定性的扫描根定位」：只采信游戏本体明确声明的文本元数据或
//! 确定性引擎/模拟器目录布局，绝不做模糊猜名、绝不解析大型二进制封包（`.pck`/`.xp3`/`.pak`）。
//! 命中的扫描根统一交由 `save_learning_service` 走既有快照与推断管线，保持单一证据口径。

use crate::domain::{
    known_folders::{documents_root, public_documents_root},
    save_candidate::is_save_container_directory,
    SaveRootType,
};
use crate::services::learning::unity_player_prefs::{read_unity_app_info, read_unity_app_info_file};
use std::{
    env,
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
};
use walkdir::WalkDir;

const MAX_ENGINE_CONFIG_BYTES: usize = 64 * 1024;
const MAX_STEAM_EMU_SCAN_ENTRIES: usize = 500;

const GENERIC_APP_NAMES: [&str; 13] = [
    "game",
    "launcher",
    "start",
    "setup",
    "play",
    "app",
    "client",
    "main",
    "runner",
    "nw",
    "electron",
    "package",
    "www",
];

#[derive(Debug, Clone, Default)]
pub(crate) struct KnownEnvRoots {
    pub local_low: Option<PathBuf>,
    pub local_app_data: Option<PathBuf>,
    pub app_data: Option<PathBuf>,
    pub documents: Option<PathBuf>,
    pub public_documents: Option<PathBuf>,
}

impl KnownEnvRoots {
    pub(crate) fn from_system() -> Self {
        Self {
            local_low: env::var_os("USERPROFILE")
                .map(|profile| PathBuf::from(profile).join("AppData").join("LocalLow")),
            local_app_data: env::var_os("LOCALAPPDATA").map(PathBuf::from),
            app_data: env::var_os("APPDATA").map(PathBuf::from),
            documents: documents_root(),
            public_documents: public_documents_root(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EngineKind {
    Unity,
    Unreal,
    RenPy,
    KiriKiri,
    GameMaker,
    NwjsElectron,
    RpgMaker,
    Godot,
    SteamEmulator,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EngineScanRoot {
    pub root_type: SaveRootType,
    pub physical_path: PathBuf,
    /// 学习模式（非 preview）允许提前挂入尚未创建的精准目录，以便游戏首次运行存档建目录后
    /// 被结束快照捕获；只读初稿（preview）只会保留磁盘上已经存在的目录。
    pub allow_uncreated_for_learning: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EngineFingerprint {
    pub engine: EngineKind,
    pub roots: Vec<EngineScanRoot>,
    pub summary_note: String,
}

/// 识别游戏本体引擎（互斥取主命中）以及叠加存在的 Steam 模拟器配置（可与任意引擎并存）。
pub(crate) fn detect_engine_fingerprints(
    managed_path: &Path,
    executable_path: &Path,
    env: &KnownEnvRoots,
) -> Vec<EngineFingerprint> {
    let mut results = Vec::new();
    if let Some(engine_fp) = detect_unity(managed_path, executable_path, env)
        .or_else(|| detect_unreal(managed_path, executable_path, env))
        .or_else(|| detect_renpy(managed_path, env))
        .or_else(|| detect_kirikiri(managed_path, executable_path, env))
        .or_else(|| detect_gamemaker(managed_path, executable_path, env))
        .or_else(|| detect_rpg_maker(managed_path))
        .or_else(|| detect_nwjs_electron(managed_path, executable_path, env))
        .or_else(|| detect_godot(managed_path, env))
    {
        results.push(engine_fp);
    }
    if let Some(steam_emu_fp) = detect_steam_emulator(managed_path, env) {
        results.push(steam_emu_fp);
    }
    results
}

fn is_safe_single_segment(segment: &str) -> bool {
    !segment.is_empty()
        && !matches!(segment, "." | "..")
        && !segment.contains(['\\', '/', ':'])
        && !segment.chars().any(char::is_control)
        && segment.chars().count() <= 128
}

fn is_generic_app_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    GENERIC_APP_NAMES.contains(&lower.as_str())
}

fn parse_safe_relative_segments(raw: &str, max_segments: usize) -> Option<Vec<String>> {
    let cleaned = raw.trim().trim_matches('"').trim_matches('\'');
    let mut segments = Vec::new();
    for part in cleaned.split(['\\', '/']) {
        let part = part.trim();
        if part.is_empty() || part == "." {
            continue;
        }
        if !is_safe_single_segment(part) {
            return None;
        }
        segments.push(part.to_string());
        if segments.len() > max_segments {
            return None;
        }
    }
    (!segments.is_empty()).then_some(segments)
}

fn join_segments(base: &Path, segments: &[String]) -> PathBuf {
    let mut path = base.to_path_buf();
    for seg in segments {
        path.push(seg);
    }
    path
}

fn read_bounded_text(path: &Path, max_bytes: usize) -> Option<String> {
    let mut bytes = Vec::new();
    File::open(path)
        .ok()?
        .take((max_bytes + 1) as u64)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > max_bytes {
        return None;
    }
    // 兼容 Windows 常见 UTF-16LE BOM 配置文件（如 KiriKiri `.cf` / 部分模拟器 `.ini`）。
    if bytes.starts_with(&[0xFF, 0xFE]) && bytes.len() >= 2 && bytes.len() % 2 == 0 {
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|chunk| u16::from_le_bytes([chunk[0], chunk[1]]))
            .collect();
        return String::from_utf16(&units).ok();
    }
    String::from_utf8(bytes).ok()
}

fn find_unique_unity_app_info(dir: &Path) -> Option<(String, String)> {
    let entries = fs::read_dir(dir).ok()?;
    let mut found = None;
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if name_str.len() <= "_Data".len()
            || !name_str[name_str.len() - "_Data".len()..].eq_ignore_ascii_case("_Data")
        {
            continue;
        }
        let info_path = entry.path().join("app.info");
        let Some(parsed) = read_unity_app_info_file(&info_path) else {
            continue;
        };
        if found.is_some() {
            // 同一目录存在多个不同的 Unity *_Data/app.info 时存在歧义，拒绝猜测。
            return None;
        }
        found = Some(parsed);
    }
    found
}

fn detect_unity(
    managed_path: &Path,
    executable_path: &Path,
    env: &KnownEnvRoots,
) -> Option<EngineFingerprint> {
    let parsed = read_unity_app_info(executable_path)
        .or_else(|| executable_path.parent().and_then(find_unique_unity_app_info))
        .or_else(|| {
            if executable_path.parent() == Some(managed_path) {
                None
            } else {
                find_unique_unity_app_info(managed_path)
            }
        })?;
    let (company, product) = parsed;
    let local_low = env.local_low.as_ref()?;
    Some(EngineFingerprint {
        engine: EngineKind::Unity,
        roots: vec![EngineScanRoot {
            root_type: SaveRootType::LocalLow,
            physical_path: local_low.join(company).join(product),
            allow_uncreated_for_learning: true,
        }],
        summary_note: "已通过 Unity 引擎元数据定位外部存档候选目录。".to_string(),
    })
}

fn detect_unreal(
    managed_path: &Path,
    executable_path: &Path,
    env: &KnownEnvRoots,
) -> Option<EngineFingerprint> {
    let has_engine_binaries = managed_path.join("Engine").join("Binaries").is_dir();
    let entries = fs::read_dir(managed_path).ok()?;
    let mut projects = Vec::new();
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if name_str.eq_ignore_ascii_case("engine")
            || name_str.eq_ignore_ascii_case("redist")
            || name_str.eq_ignore_ascii_case("_commonredist")
            || !is_safe_single_segment(name_str)
        {
            continue;
        }
        let path = entry.path();
        let has_paks = path.join("Content").join("Paks").is_dir();
        let has_portable_saves =
            has_engine_binaries && path.join("Saved").join("SaveGames").is_dir();
        if has_paks || has_portable_saves {
            projects.push((name_str.to_string(), path));
        }
    }
    if projects.is_empty() {
        return None;
    }

    let selected = if projects.len() == 1 {
        projects.into_iter().next()?
    } else {
        // 多个候选工程目录时，仅当启动程序路径明确落入其中唯一一个工程目录才采信。
        let exe_matches: Vec<_> = projects
            .into_iter()
            .filter(|(_, project_dir)| executable_path.starts_with(project_dir))
            .collect();
        if exe_matches.len() != 1 {
            return None;
        }
        exe_matches.into_iter().next()?
    };

    let (project_name, project_dir) = selected;
    let mut roots = Vec::new();
    // 精准落到 `<Project>\Saved` 而非 `Saved\SaveGames`：
    // 1. `SaveGames` 会命中 `is_potentially_shared_save_root`（避免误判成多游戏共享根）；
    // 2. 同时兼容部分 UE 游戏使用 `Saved\Saves` / `Saved\SaveData` 的情形；
    // 3. `Saved\Logs` / `Saved\Crashes` / `Saved\Config\*.ini` 已由噪音与通用配置规则过滤。
    if let Some(local_app_data) = &env.local_app_data {
        roots.push(EngineScanRoot {
            root_type: SaveRootType::LocalAppData,
            physical_path: local_app_data.join(&project_name).join("Saved"),
            allow_uncreated_for_learning: true,
        });
    }
    roots.push(EngineScanRoot {
        root_type: SaveRootType::ManagedGame,
        physical_path: project_dir.join("Saved"),
        allow_uncreated_for_learning: true,
    });

    Some(EngineFingerprint {
        engine: EngineKind::Unreal,
        roots,
        summary_note: "已通过 Unreal 引擎结构定位存档候选目录。".to_string(),
    })
}

fn parse_renpy_save_directory(options_rpy: &str) -> Option<String> {
    for raw_line in options_rpy.trim_start_matches('\u{feff}').lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let body = line
            .strip_prefix("define ")
            .map(str::trim_start)
            .unwrap_or(line);
        let Some(rest) = body.strip_prefix("config.save_directory") else {
            continue;
        };
        let rest = rest.trim_start();
        let Some(value_part) = rest.strip_prefix('=') else {
            continue;
        };
        let value_part = value_part.trim_start();
        if let Some(parsed) = parse_quoted_string_literal(value_part) {
            if is_safe_single_segment(&parsed) {
                return Some(parsed);
            }
        }
    }
    None
}

fn parse_quoted_string_literal(input: &str) -> Option<String> {
    // 支持 `"..."`、`'...'` 以及带 `u`/`r` 前缀的 Python 字面量（拒绝复杂表达式拼接）。
    let trimmed = input
        .strip_prefix('u')
        .or_else(|| input.strip_prefix('U'))
        .or_else(|| input.strip_prefix('r'))
        .or_else(|| input.strip_prefix('R'))
        .filter(|rest| rest.starts_with('"') || rest.starts_with('\''))
        .unwrap_or(input);
    let mut chars = trimmed.chars();
    let quote = chars.next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let mut result = String::new();
    let mut escaped = false;
    let mut closed = false;
    for ch in chars.by_ref() {
        if escaped {
            match ch {
                '\\' | '"' | '\'' => result.push(ch),
                _ => return None,
            }
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == quote {
            closed = true;
            break;
        } else {
            result.push(ch);
        }
    }
    if !closed {
        return None;
    }
    let trailing = chars.as_str().trim();
    if !trailing.is_empty() && !trailing.starts_with('#') {
        return None;
    }
    Some(result)
}

fn detect_renpy(managed_path: &Path, env: &KnownEnvRoots) -> Option<EngineFingerprint> {
    if !managed_path.join("renpy").is_dir() || !managed_path.join("game").is_dir() {
        return None;
    }
    let mut roots = Vec::new();
    let options_path = managed_path.join("game").join("options.rpy");
    if let Some(content) = read_bounded_text(&options_path, MAX_ENGINE_CONFIG_BYTES) {
        if let Some(save_dir) = parse_renpy_save_directory(&content) {
            if let Some(app_data) = &env.app_data {
                roots.push(EngineScanRoot {
                    root_type: SaveRootType::AppData,
                    physical_path: app_data.join("RenPy").join(save_dir),
                    allow_uncreated_for_learning: true,
                });
            }
        }
    }
    roots.push(EngineScanRoot {
        root_type: SaveRootType::ManagedGame,
        physical_path: managed_path.join("game").join("saves"),
        allow_uncreated_for_learning: true,
    });
    Some(EngineFingerprint {
        engine: EngineKind::RenPy,
        roots,
        summary_note: "已通过 Ren'Py 引擎配置定位存档候选目录。".to_string(),
    })
}

fn dir_has_extension(dir: &Path, ext: &str) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        entry.file_type().is_ok_and(|ft| ft.is_file())
            && entry
                .path()
                .extension()
                .and_then(|v| v.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case(ext))
    })
}

fn find_unique_file_with_extension(dir: &Path, ext: &str) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    let mut found = None;
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|ft| ft.is_file()) {
            continue;
        }
        if entry
            .path()
            .extension()
            .and_then(|v| v.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case(ext))
        {
            if found.is_some() {
                return None;
            }
            found = Some(entry.path());
        }
    }
    found
}

fn parse_kirikiri_datapath(
    cf_content: &str,
    exe_dir: &Path,
    env: &KnownEnvRoots,
) -> Option<(SaveRootType, PathBuf)> {
    for raw_line in cf_content.trim_start_matches('\u{feff}').lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
            continue;
        }
        let Some((key, raw_value)) = line.split_once('=') else {
            continue;
        };
        if !key.trim().eq_ignore_ascii_case("datapath") {
            continue;
        }
        let value = raw_value.trim().trim_matches('"').trim_matches('\'');
        let lower = value.to_ascii_lowercase();
        let (root_type, base, rest) = if lower.starts_with("$(savedata)") {
            (
                SaveRootType::AppData,
                env.app_data.as_deref()?,
                &value["$(savedata)".len()..],
            )
        } else if lower.starts_with("$(appdata)") {
            (
                SaveRootType::AppData,
                env.app_data.as_deref()?,
                &value["$(appdata)".len()..],
            )
        } else if lower.starts_with("$(localappdata)") {
            (
                SaveRootType::LocalAppData,
                env.local_app_data.as_deref()?,
                &value["$(localappdata)".len()..],
            )
        } else if lower.starts_with("$(personal)") {
            (
                SaveRootType::Documents,
                env.documents.as_deref()?,
                &value["$(personal)".len()..],
            )
        } else if lower.starts_with("$(exepath)") {
            (
                SaveRootType::ManagedGame,
                exe_dir,
                &value["$(exepath)".len()..],
            )
        } else {
            return None;
        };
        let segments = parse_safe_relative_segments(rest, 4)?;
        let mut target = join_segments(base, &segments);
        // 若外部配置显式指向 `<厂商>/<游戏>/savedata` 这类游戏专属子容器，将扫描根上提一级到
        // `<厂商>/<游戏>`，避免尾段 `savedata` 被 `is_potentially_shared_save_root` 误判为多游戏共享根；
        // 仅在至少有 2 段相对路径时上提，绝不把 `%APPDATA%` / `Documents` 顶层本身作为扫描根。
        if root_type != SaveRootType::ManagedGame
            && segments.len() >= 2
            && is_save_container_directory(&target)
        {
            if let Some(parent) = target.parent() {
                target = parent.to_path_buf();
            }
        }
        return Some((root_type, target));
    }
    None
}

fn detect_kirikiri(
    managed_path: &Path,
    executable_path: &Path,
    env: &KnownEnvRoots,
) -> Option<EngineFingerprint> {
    let exe_dir = executable_path.parent().unwrap_or(managed_path);
    let matching_cf = executable_path
        .file_stem()
        .map(|stem| {
            let mut name = stem.to_os_string();
            name.push(".cf");
            exe_dir.join(name)
        })
        .filter(|path| path.is_file());
    let has_xp3 = dir_has_extension(exe_dir, "xp3")
        || (exe_dir != managed_path && dir_has_extension(managed_path, "xp3"));
    if matching_cf.is_none() && !has_xp3 {
        return None;
    }

    let cf_path = matching_cf
        .or_else(|| find_unique_file_with_extension(exe_dir, "cf"))
        .or_else(|| {
            if exe_dir != managed_path {
                find_unique_file_with_extension(managed_path, "cf")
            } else {
                None
            }
        });

    let mut roots = Vec::new();
    if let Some(cf) = cf_path {
        if let Some(content) = read_bounded_text(&cf, MAX_ENGINE_CONFIG_BYTES) {
            if let Some((root_type, path)) = parse_kirikiri_datapath(&content, exe_dir, env) {
                roots.push(EngineScanRoot {
                    root_type,
                    physical_path: path,
                    allow_uncreated_for_learning: true,
                });
            }
        }
    }

    let portable_savedata = exe_dir.join("savedata");
    if !roots
        .iter()
        .any(|existing| existing.physical_path == portable_savedata)
    {
        roots.push(EngineScanRoot {
            root_type: SaveRootType::ManagedGame,
            physical_path: portable_savedata,
            allow_uncreated_for_learning: true,
        });
    }

    Some(EngineFingerprint {
        engine: EngineKind::KiriKiri,
        roots,
        summary_note: "已通过 KiriKiri 引擎配置定位存档候选目录。".to_string(),
    })
}

fn detect_gamemaker(
    managed_path: &Path,
    executable_path: &Path,
    env: &KnownEnvRoots,
) -> Option<EngineFingerprint> {
    let exe_dir = executable_path.parent().unwrap_or(managed_path);
    let has_data_win =
        exe_dir.join("data.win").is_file() || managed_path.join("data.win").is_file();
    if !has_data_win {
        return None;
    }
    let exe_stem = executable_path.file_stem()?.to_str()?.trim();
    if !is_safe_single_segment(exe_stem) || is_generic_app_name(exe_stem) {
        return None;
    }
    let local_app_data = env.local_app_data.as_ref()?;
    Some(EngineFingerprint {
        engine: EngineKind::GameMaker,
        roots: vec![EngineScanRoot {
            root_type: SaveRootType::LocalAppData,
            physical_path: local_app_data.join(exe_stem),
            allow_uncreated_for_learning: true,
        }],
        summary_note: "已通过 GameMaker 引擎结构定位外部存档候选目录。".to_string(),
    })
}

fn detect_nwjs_electron(
    managed_path: &Path,
    executable_path: &Path,
    env: &KnownEnvRoots,
) -> Option<EngineFingerprint> {
    let exe_dir = executable_path.parent().unwrap_or(managed_path);
    let is_electron = managed_path
        .join("resources")
        .join("app")
        .join("package.json")
        .is_file()
        || exe_dir
            .join("resources")
            .join("app")
            .join("package.json")
            .is_file();
    let is_nwjs = [exe_dir, managed_path].iter().any(|dir| {
        dir.join("nw.dll").is_file()
            || dir.join("nw_elf.dll").is_file()
            || dir.join("nw.pak").is_file()
            || dir.join("tyrano").is_dir()
    });
    if !is_electron && !is_nwjs {
        return None;
    }

    let pkg_candidates = [
        exe_dir.join("resources").join("app").join("package.json"),
        managed_path
            .join("resources")
            .join("app")
            .join("package.json"),
        exe_dir.join("package.json"),
        managed_path.join("package.json"),
        managed_path.join("www").join("package.json"),
    ];
    let app_name = pkg_candidates.iter().find_map(|path| {
        let content = read_bounded_text(path, MAX_ENGINE_CONFIG_BYTES)?;
        let parsed: serde_json::Value = serde_json::from_str(&content).ok()?;
        let name = parsed.get("name")?.as_str()?.trim();
        if is_safe_single_segment(name)
            && !is_generic_app_name(name)
            && !name.eq_ignore_ascii_case("tyranoproject")
        {
            Some(name.to_string())
        } else {
            None
        }
    })?;

    let mut roots = Vec::new();
    if is_electron {
        if let Some(app_data) = &env.app_data {
            roots.push(EngineScanRoot {
                root_type: SaveRootType::AppData,
                physical_path: app_data.join(&app_name),
                allow_uncreated_for_learning: true,
            });
        }
    }
    if is_nwjs {
        if let Some(local_app_data) = &env.local_app_data {
            roots.push(EngineScanRoot {
                root_type: SaveRootType::LocalAppData,
                physical_path: local_app_data.join(&app_name),
                allow_uncreated_for_learning: true,
            });
        }
        if let Some(app_data) = &env.app_data {
            roots.push(EngineScanRoot {
                root_type: SaveRootType::AppData,
                physical_path: app_data.join(&app_name),
                allow_uncreated_for_learning: true,
            });
        }
    }
    if roots.is_empty() {
        return None;
    }

    Some(EngineFingerprint {
        engine: EngineKind::NwjsElectron,
        roots,
        summary_note: "已通过 NW.js / Electron 应用配置定位外部存档候选目录。".to_string(),
    })
}

fn detect_rpg_maker(managed_path: &Path) -> Option<EngineFingerprint> {
    if managed_path
        .join("www")
        .join("js")
        .join("rpg_core.js")
        .is_file()
    {
        return Some(EngineFingerprint {
            engine: EngineKind::RpgMaker,
            roots: vec![EngineScanRoot {
                root_type: SaveRootType::ManagedGame,
                physical_path: managed_path.join("www").join("save"),
                allow_uncreated_for_learning: true,
            }],
            summary_note: "已通过 RPG Maker MV 引擎结构定位存档候选目录。".to_string(),
        });
    }
    if managed_path.join("js").join("rmmz_core.js").is_file() {
        return Some(EngineFingerprint {
            engine: EngineKind::RpgMaker,
            roots: vec![EngineScanRoot {
                root_type: SaveRootType::ManagedGame,
                physical_path: managed_path.join("save"),
                allow_uncreated_for_learning: true,
            }],
            summary_note: "已通过 RPG Maker MZ 引擎结构定位存档候选目录。".to_string(),
        });
    }
    None
}

fn parse_godot_user_dir_name(config: &str) -> Option<String> {
    let mut in_application = false;
    let mut app_name: Option<String> = None;
    let mut custom_dir: Option<String> = None;
    let mut use_custom_user_dir = false;

    for raw_line in config.trim_start_matches('\u{feff}').lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_application = line.eq_ignore_ascii_case("[application]");
            continue;
        }
        if !in_application {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let value = value.trim();
        if key == "config/use_custom_user_dir" {
            use_custom_user_dir = value.eq_ignore_ascii_case("true");
        } else if key == "config/custom_user_dir_name" {
            if let Some(parsed) = parse_quoted_string_literal(value) {
                if is_safe_single_segment(&parsed) {
                    custom_dir = Some(parsed);
                }
            }
        } else if key == "config/name" {
            if let Some(parsed) = parse_quoted_string_literal(value) {
                if is_safe_single_segment(&parsed) {
                    app_name = Some(parsed);
                }
            }
        }
    }

    if use_custom_user_dir {
        if let Some(custom) = custom_dir {
            return Some(custom);
        }
    }
    app_name
}

fn detect_godot(managed_path: &Path, env: &KnownEnvRoots) -> Option<EngineFingerprint> {
    let app_data = env.app_data.as_ref()?;
    for file_name in ["override.cfg", "project.godot"] {
        let cfg_path = managed_path.join(file_name);
        if let Some(content) = read_bounded_text(&cfg_path, MAX_ENGINE_CONFIG_BYTES) {
            if let Some(dir_name) = parse_godot_user_dir_name(&content) {
                return Some(EngineFingerprint {
                    engine: EngineKind::Godot,
                    roots: vec![EngineScanRoot {
                        root_type: SaveRootType::AppData,
                        physical_path: app_data
                            .join("Godot")
                            .join("app_userdata")
                            .join(dir_name),
                        allow_uncreated_for_learning: true,
                    }],
                    summary_note: "已通过 Godot 引擎配置定位外部存档候选目录。".to_string(),
                });
            }
        }
    }
    None
}

fn is_valid_steam_appid(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed.len() >= 2 && trimmed.len() <= 12 && trimmed.chars().all(|c| c.is_ascii_digit())
}

fn parse_ini_appid(content: &str) -> Option<String> {
    for raw_line in content.trim_start_matches('\u{feff}').lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key_lower = key.trim().to_ascii_lowercase();
        if matches!(key_lower.as_str(), "appid" | "id") {
            let candidate = value
                .split([';', '#'])
                .next()
                .unwrap_or_default()
                .trim()
                .trim_matches('"')
                .trim_matches('\'');
            if is_valid_steam_appid(candidate) {
                return Some(candidate.to_string());
            }
        }
    }
    None
}

fn push_unique_engine_root(roots: &mut Vec<EngineScanRoot>, candidate: EngineScanRoot) {
    if !roots
        .iter()
        .any(|existing| existing.physical_path == candidate.physical_path)
    {
        roots.push(candidate);
    }
}

fn detect_steam_emulator(managed_path: &Path, env: &KnownEnvRoots) -> Option<EngineFingerprint> {
    if !managed_path.is_dir() {
        return None;
    }

    let mut has_goldberg = false;
    let mut has_rune = false;
    let mut has_codex = false;
    let mut has_onlinefix = false;
    let mut has_flt = false;
    let mut has_tenoke = false;
    let mut appids: Vec<String> = Vec::new();
    let mut portable_roots: Vec<PathBuf> = Vec::new();

    let mut push_appid = |appid: String| {
        if !appids.contains(&appid) {
            appids.push(appid);
        }
    };

    for entry in WalkDir::new(managed_path)
        .follow_links(false)
        .max_depth(3)
        .into_iter()
        .take(MAX_STEAM_EMU_SCAN_ENTRIES)
        .filter_map(Result::ok)
    {
        let name_lower = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if entry.file_type().is_dir() {
            if name_lower == "steam_settings" {
                has_goldberg = true;
                let appid_file = entry.path().join("steam_appid.txt");
                if let Some(content) = read_bounded_text(&appid_file, 128) {
                    let trimmed = content.trim_start_matches('\u{feff}').trim();
                    if is_valid_steam_appid(trimmed) {
                        push_appid(trimmed.to_string());
                    }
                }
                let local_save_file = entry.path().join("local_save.txt");
                if let Some(content) = read_bounded_text(&local_save_file, 1024) {
                    if let Some(rel) = content
                        .trim_start_matches('\u{feff}')
                        .lines()
                        .map(str::trim)
                        .find(|line| !line.is_empty() && !line.starts_with('#'))
                        .and_then(|line| parse_safe_relative_segments(line, 4))
                    {
                        if let Some(parent) = entry.path().parent() {
                            portable_roots.push(join_segments(parent, &rel));
                        }
                    }
                }
            }
            continue;
        }
        if !entry.file_type().is_file() {
            continue;
        }

        match name_lower.as_str() {
            "steam_appid.txt" => {
                if let Some(content) = read_bounded_text(entry.path(), 128) {
                    let trimmed = content.trim_start_matches('\u{feff}').trim();
                    if is_valid_steam_appid(trimmed) {
                        push_appid(trimmed.to_string());
                    }
                }
            }
            "steam_emu.ini" => {
                if let Some(content) = read_bounded_text(entry.path(), MAX_ENGINE_CONFIG_BYTES) {
                    if let Some(appid) = parse_ini_appid(&content) {
                        push_appid(appid);
                    }
                    let upper = content.to_ascii_uppercase();
                    if upper.contains("RUNE") {
                        has_rune = true;
                    }
                    if upper.contains("CODEX") {
                        has_codex = true;
                    }
                }
            }
            "rune.ini" => {
                has_rune = true;
                if let Some(content) = read_bounded_text(entry.path(), MAX_ENGINE_CONFIG_BYTES) {
                    if let Some(appid) = parse_ini_appid(&content) {
                        push_appid(appid);
                    }
                }
            }
            "codex.ini" => {
                has_codex = true;
                if let Some(content) = read_bounded_text(entry.path(), MAX_ENGINE_CONFIG_BYTES) {
                    if let Some(appid) = parse_ini_appid(&content) {
                        push_appid(appid);
                    }
                }
            }
            "onlinefix.ini" => {
                has_onlinefix = true;
                if let Some(content) = read_bounded_text(entry.path(), MAX_ENGINE_CONFIG_BYTES) {
                    if let Some(appid) = parse_ini_appid(&content) {
                        push_appid(appid);
                    }
                }
            }
            "onlinefix64.dll" | "onlinefix.dll" => {
                has_onlinefix = true;
            }
            "flt.ini" => {
                has_flt = true;
                if let Some(content) = read_bounded_text(entry.path(), MAX_ENGINE_CONFIG_BYTES) {
                    if let Some(appid) = parse_ini_appid(&content) {
                        push_appid(appid);
                    }
                }
            }
            "tenoke.ini" => {
                has_tenoke = true;
                if let Some(content) = read_bounded_text(entry.path(), MAX_ENGINE_CONFIG_BYTES) {
                    if let Some(appid) = parse_ini_appid(&content) {
                        push_appid(appid);
                    }
                }
                if let Some(parent) = entry.path().parent() {
                    let steam_data = parent.join("SteamData");
                    if steam_data.is_dir() {
                        portable_roots.push(steam_data);
                    }
                }
            }
            _ => {}
        }
    }

    let mut roots = Vec::new();
    for portable in portable_roots {
        push_unique_engine_root(
            &mut roots,
            EngineScanRoot {
                root_type: SaveRootType::ManagedGame,
                physical_path: portable,
                allow_uncreated_for_learning: true,
            },
        );
    }

    for appid in &appids {
        if has_goldberg {
            if let Some(app_data) = &env.app_data {
                push_unique_engine_root(
                    &mut roots,
                    EngineScanRoot {
                        root_type: SaveRootType::AppData,
                        physical_path: app_data.join("Goldberg SteamEmu Saves").join(appid),
                        allow_uncreated_for_learning: true,
                    },
                );
                push_unique_engine_root(
                    &mut roots,
                    EngineScanRoot {
                        root_type: SaveRootType::AppData,
                        physical_path: app_data.join("GSE Saves").join(appid),
                        allow_uncreated_for_learning: true,
                    },
                );
            }
        }
        if has_rune {
            if let Some(public_docs) = &env.public_documents {
                push_unique_engine_root(
                    &mut roots,
                    EngineScanRoot {
                        root_type: SaveRootType::Documents,
                        physical_path: public_docs.join("Steam").join("RUNE").join(appid),
                        allow_uncreated_for_learning: true,
                    },
                );
            }
        }
        if has_codex {
            if let Some(public_docs) = &env.public_documents {
                push_unique_engine_root(
                    &mut roots,
                    EngineScanRoot {
                        root_type: SaveRootType::Documents,
                        physical_path: public_docs.join("Steam").join("CODEX").join(appid),
                        allow_uncreated_for_learning: true,
                    },
                );
            }
        }
        if has_onlinefix {
            if let Some(public_docs) = &env.public_documents {
                push_unique_engine_root(
                    &mut roots,
                    EngineScanRoot {
                        root_type: SaveRootType::Documents,
                        physical_path: public_docs.join("OnlineFix").join(appid),
                        allow_uncreated_for_learning: true,
                    },
                );
            }
        }
        if has_flt {
            if let Some(app_data) = &env.app_data {
                push_unique_engine_root(
                    &mut roots,
                    EngineScanRoot {
                        root_type: SaveRootType::AppData,
                        physical_path: app_data.join("FLT").join(appid),
                        allow_uncreated_for_learning: true,
                    },
                );
            }
        }
        if has_tenoke {
            if let Some(app_data) = &env.app_data {
                push_unique_engine_root(
                    &mut roots,
                    EngineScanRoot {
                        root_type: SaveRootType::AppData,
                        physical_path: app_data.join("TENOKE").join(appid),
                        allow_uncreated_for_learning: true,
                    },
                );
            }
        }
    }

    if roots.is_empty() {
        return None;
    }

    Some(EngineFingerprint {
        engine: EngineKind::SteamEmulator,
        roots,
        summary_note: "已通过 Steam 模拟器配置定位存档候选目录。".to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TempDirGuard {
        path: PathBuf,
    }

    impl TempDirGuard {
        fn new(label: &str) -> Self {
            let unique = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let path = env::temp_dir().join(format!(
                "gamesaver-engine-fp-{label}-{}-{unique}",
                std::process::id()
            ));
            fs::create_dir_all(&path).expect("create temp dir");
            Self { path }
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn test_env(root: &Path) -> KnownEnvRoots {
        KnownEnvRoots {
            local_low: Some(root.join("LocalLow")),
            local_app_data: Some(root.join("LocalAppData")),
            app_data: Some(root.join("AppData")),
            documents: Some(root.join("Documents")),
            public_documents: Some(root.join("PublicDocuments")),
        }
    }

    #[test]
    fn unity_app_info_locates_exact_local_low_and_supports_unique_launcher_fallback() {
        let dir = TempDirGuard::new("unity");
        let game = dir.path.join("MyUnityGame");
        let data = game.join("Codename_Data");
        fs::create_dir_all(&data).unwrap();
        fs::write(
            data.join("app.info"),
            "\u{feff}Studio Alpha\r\n幻夢テスト\r\n",
        )
        .unwrap();
        let env_roots = test_env(&dir.path);

        let direct = detect_engine_fingerprints(&game, &game.join("Codename.exe"), &env_roots);
        assert_eq!(direct.len(), 1);
        assert_eq!(direct[0].engine, EngineKind::Unity);
        assert_eq!(
            direct[0].roots[0].physical_path,
            dir.path
                .join("LocalLow")
                .join("Studio Alpha")
                .join("幻夢テスト")
        );
        assert_eq!(direct[0].roots[0].root_type, SaveRootType::LocalLow);

        let fallback = detect_engine_fingerprints(&game, &game.join("Launcher.exe"), &env_roots);
        assert_eq!(fallback[0].roots, direct[0].roots);

        let second = game.join("Second_Data");
        fs::create_dir_all(&second).unwrap();
        fs::write(second.join("app.info"), "Other\nGame\n").unwrap();
        assert!(detect_engine_fingerprints(&game, &game.join("Launcher.exe"), &env_roots).is_empty());
    }

    #[test]
    fn unity_rejects_malformed_or_traversal_app_info() {
        let dir = TempDirGuard::new("unity-bad");
        let game = dir.path.join("BadUnity");
        let data = game.join("Game_Data");
        fs::create_dir_all(&data).unwrap();
        fs::write(data.join("app.info"), "..\\Escape\nGame\n").unwrap();
        assert!(
            detect_engine_fingerprints(&game, &game.join("Game.exe"), &test_env(&dir.path))
                .is_empty()
        );
    }

    #[test]
    fn unreal_locates_local_app_data_and_portable_saved_dirs() {
        let dir = TempDirGuard::new("unreal");
        let game = dir.path.join("DisplayTitle");
        fs::create_dir_all(game.join("Engine").join("Binaries")).unwrap();
        fs::create_dir_all(game.join("ProjectNebula").join("Content").join("Paks")).unwrap();
        let env_roots = test_env(&dir.path);

        let fps = detect_engine_fingerprints(&game, &game.join("DisplayTitle.exe"), &env_roots);
        assert_eq!(fps.len(), 1);
        let fp = &fps[0];
        assert_eq!(fp.engine, EngineKind::Unreal);
        assert_eq!(fp.roots.len(), 2);
        assert_eq!(fp.roots[0].root_type, SaveRootType::LocalAppData);
        assert_eq!(
            fp.roots[0].physical_path,
            dir.path
                .join("LocalAppData")
                .join("ProjectNebula")
                .join("Saved")
        );
        assert_eq!(fp.roots[1].root_type, SaveRootType::ManagedGame);
        assert_eq!(fp.roots[1].physical_path, game.join("ProjectNebula").join("Saved"));
    }

    #[test]
    fn renpy_parses_options_rpy_and_ignores_comments_or_unsafe_values() {
        assert_eq!(
            parse_renpy_save_directory(
                "# define config.save_directory = \"CommentedOut\"\n\
                 define config.save_directory = \"MyVN-1712345678\" # trailing comment\n"
            )
            .as_deref(),
            Some("MyVN-1712345678")
        );
        assert_eq!(
            parse_renpy_save_directory("config.save_directory = 'SingleQuoted'\n").as_deref(),
            Some("SingleQuoted")
        );
        assert!(parse_renpy_save_directory("define config.save_directory = '../bad'\n").is_none());
        assert!(
            parse_renpy_save_directory("define config.save_directory = 'a' + 'b'\n").is_none()
        );

        let dir = TempDirGuard::new("renpy");
        let game = dir.path.join("VisualNovel");
        fs::create_dir_all(game.join("renpy")).unwrap();
        fs::create_dir_all(game.join("game")).unwrap();
        fs::write(
            game.join("game").join("options.rpy"),
            "define config.save_directory = \"VNProject-998877\"\n",
        )
        .unwrap();
        let env_roots = test_env(&dir.path);
        let fps = detect_engine_fingerprints(&game, &game.join("VisualNovel.exe"), &env_roots);
        assert_eq!(fps.len(), 1);
        let fp = &fps[0];
        assert_eq!(fp.engine, EngineKind::RenPy);
        assert_eq!(fp.roots[0].root_type, SaveRootType::AppData);
        assert_eq!(
            fp.roots[0].physical_path,
            dir.path.join("AppData").join("RenPy").join("VNProject-998877")
        );
        assert_eq!(fp.roots[1].root_type, SaveRootType::ManagedGame);
        assert_eq!(fp.roots[1].physical_path, game.join("game").join("saves"));
    }

    #[test]
    fn kirikiri_parses_utf8_and_utf16le_cf_macros_and_blocks_traversal() {
        let dir = TempDirGuard::new("kirikiri");
        let env_roots = test_env(&dir.path);
        let game = dir.path.join("GalGame");
        fs::create_dir_all(&game).unwrap();
        fs::write(game.join("data.xp3"), b"xp3").unwrap();

        // 写入 UTF-16LE BOM 格式的 .cf 配置
        let text = "datapath=\"$(savedata)\\CircleA\\MyGal\"\r\n";
        let mut utf16 = vec![0xFFu8, 0xFEu8];
        for unit in text.encode_utf16() {
            utf16.extend_from_slice(&unit.to_le_bytes());
        }
        fs::write(game.join("MyGal.cf"), utf16).unwrap();

        let fps = detect_engine_fingerprints(&game, &game.join("MyGal.exe"), &env_roots);
        assert_eq!(fps.len(), 1);
        assert_eq!(fps[0].engine, EngineKind::KiriKiri);
        assert_eq!(fps[0].roots[0].root_type, SaveRootType::AppData);
        assert_eq!(
            fps[0].roots[0].physical_path,
            dir.path.join("AppData").join("CircleA").join("MyGal")
        );
        assert_eq!(fps[0].roots[1].physical_path, game.join("savedata"));

        // 路径穿越被拒绝
        assert!(parse_kirikiri_datapath("datapath=$(personal)\\..\\Escape\n", &game, &env_roots).is_none());
        // $(personal)\StudioB\SaveData 会上提一级到游戏专属父目录 StudioB，避免 SaveData 被判共享根
        assert_eq!(
            parse_kirikiri_datapath("datapath=$(personal)\\StudioB\\SaveData\n", &game, &env_roots),
            Some((
                SaveRootType::Documents,
                dir.path.join("Documents").join("StudioB")
            ))
        );
    }

    #[test]
    fn gamemaker_and_nwjs_electron_locate_external_dirs_and_reject_generic_names() {
        let dir = TempDirGuard::new("gm-nwjs");
        let env_roots = test_env(&dir.path);

        let gm = dir.path.join("PixelAction");
        fs::create_dir_all(&gm).unwrap();
        fs::write(gm.join("data.win"), b"FORM").unwrap();
        let fp_gm = detect_engine_fingerprints(&gm, &gm.join("KatanaHero.exe"), &env_roots);
        assert_eq!(fp_gm.len(), 1);
        assert_eq!(fp_gm[0].engine, EngineKind::GameMaker);
        assert_eq!(
            fp_gm[0].roots[0].physical_path,
            dir.path.join("LocalAppData").join("KatanaHero")
        );
        // 过于通用的 Game.exe 必须拒绝
        assert!(detect_engine_fingerprints(&gm, &gm.join("Game.exe"), &env_roots).is_empty());

        let nw = dir.path.join("TyranoTitle");
        fs::create_dir_all(nw.join("tyrano")).unwrap();
        fs::write(nw.join("package.json"), r#"{"name": "secret_vn_pkg"}"#).unwrap();
        let fp_nw = detect_engine_fingerprints(&nw, &nw.join("Game.exe"), &env_roots);
        assert_eq!(fp_nw.len(), 1);
        assert_eq!(fp_nw[0].engine, EngineKind::NwjsElectron);
        assert_eq!(
            fp_nw[0].roots[0].physical_path,
            dir.path.join("LocalAppData").join("secret_vn_pkg")
        );
        assert_eq!(
            fp_nw[0].roots[1].physical_path,
            dir.path.join("AppData").join("secret_vn_pkg")
        );

        let electron = dir.path.join("ElectronTitle");
        fs::create_dir_all(electron.join("resources").join("app")).unwrap();
        fs::write(
            electron.join("resources").join("app").join("package.json"),
            r#"{"name": "nebula-reader"}"#,
        )
        .unwrap();
        let fp_el = detect_engine_fingerprints(&electron, &electron.join("App.exe"), &env_roots);
        assert_eq!(fp_el.len(), 1);
        assert_eq!(fp_el[0].engine, EngineKind::NwjsElectron);
        assert_eq!(
            fp_el[0].roots[0].physical_path,
            dir.path.join("AppData").join("nebula-reader")
        );
    }

    #[test]
    fn steam_emulator_coexists_with_game_engine_and_detects_goldberg_rune_onlinefix() {
        let dir = TempDirGuard::new("steam-emu");
        let env_roots = test_env(&dir.path);

        // Unity 游戏 + Goldberg SteamEmu 共存
        let unity_gse = dir.path.join("UnityGoldberg");
        fs::create_dir_all(unity_gse.join("Hero_Data")).unwrap();
        fs::write(
            unity_gse.join("Hero_Data").join("app.info"),
            "IndieCo\nHeroQuest\n",
        )
        .unwrap();
        fs::create_dir_all(unity_gse.join("steam_settings")).unwrap();
        fs::write(unity_gse.join("steam_settings").join("steam_appid.txt"), "1903340\n").unwrap();
        fs::write(unity_gse.join("steam_settings").join("local_save.txt"), "portable_saves\n")
            .unwrap();

        let fps = detect_engine_fingerprints(&unity_gse, &unity_gse.join("Hero.exe"), &env_roots);
        assert_eq!(fps.len(), 2, "Unity 引擎与 Goldberg 模拟器指纹应同时命中");
        assert_eq!(fps[0].engine, EngineKind::Unity);
        assert_eq!(fps[1].engine, EngineKind::SteamEmulator);
        let emu_paths: Vec<&PathBuf> = fps[1].roots.iter().map(|r| &r.physical_path).collect();
        assert!(emu_paths.contains(&&unity_gse.join("portable_saves")));
        assert!(emu_paths.contains(&&dir.path.join("AppData").join("Goldberg SteamEmu Saves").join("1903340")));
        assert!(emu_paths.contains(&&dir.path.join("AppData").join("GSE Saves").join("1903340")));

        // RUNE + OnlineFix
        let rune_game = dir.path.join("RuneGame");
        fs::create_dir_all(&rune_game).unwrap();
        fs::write(rune_game.join("steam_emu.ini"), "[Settings]\nAppId=123456\nUserName=RUNE\n")
            .unwrap();
        fs::write(rune_game.join("OnlineFix64.dll"), b"dll").unwrap();
        let fps_rune = detect_engine_fingerprints(&rune_game, &rune_game.join("Game.exe"), &env_roots);
        assert_eq!(fps_rune.len(), 1);
        assert_eq!(fps_rune[0].engine, EngineKind::SteamEmulator);
        let rune_paths: Vec<&PathBuf> = fps_rune[0].roots.iter().map(|r| &r.physical_path).collect();
        assert!(rune_paths.contains(&&dir.path.join("PublicDocuments").join("Steam").join("RUNE").join("123456")));
        assert!(rune_paths.contains(&&dir.path.join("PublicDocuments").join("OnlineFix").join("123456")));
    }

    #[test]
    fn rpg_maker_and_godot_detect_deterministic_save_locations() {
        let dir = TempDirGuard::new("rm-godot");
        let env_roots = test_env(&dir.path);

        let mv = dir.path.join("RpgMV");
        fs::create_dir_all(mv.join("www").join("js")).unwrap();
        fs::write(mv.join("www").join("js").join("rpg_core.js"), "// mv").unwrap();
        let fp_mv = detect_engine_fingerprints(&mv, &mv.join("Game.exe"), &env_roots);
        assert_eq!(fp_mv[0].engine, EngineKind::RpgMaker);
        assert_eq!(fp_mv[0].roots[0].physical_path, mv.join("www").join("save"));

        let mz = dir.path.join("RpgMZ");
        fs::create_dir_all(mz.join("js")).unwrap();
        fs::write(mz.join("js").join("rmmz_core.js"), "// mz").unwrap();
        let fp_mz = detect_engine_fingerprints(&mz, &mz.join("Game.exe"), &env_roots);
        assert_eq!(fp_mz[0].engine, EngineKind::RpgMaker);
        assert_eq!(fp_mz[0].roots[0].physical_path, mz.join("save"));

        let godot = dir.path.join("GodotGame");
        fs::create_dir_all(&godot).unwrap();
        fs::write(
            godot.join("project.godot"),
            "[application]\nconfig/name=\"FallbackName\"\nconfig/use_custom_user_dir=true\nconfig/custom_user_dir_name=\"CustomSaveDir\"\n",
        )
        .unwrap();
        let fp_godot = detect_engine_fingerprints(&godot, &godot.join("GodotGame.exe"), &env_roots);
        assert_eq!(fp_godot[0].engine, EngineKind::Godot);
        assert_eq!(
            fp_godot[0].roots[0].physical_path,
            dir.path
                .join("AppData")
                .join("Godot")
                .join("app_userdata")
                .join("CustomSaveDir")
        );

        let plain = dir.path.join("PlainGame");
        fs::create_dir_all(&plain).unwrap();
        assert!(detect_engine_fingerprints(&plain, &plain.join("Game.exe"), &env_roots).is_empty());
    }
}
