use crate::error::RuleEngineError;
use crate::identity::is_generic_engine_product;
use crate::plugins::parse_unity_company_product;
use pelite::pe32::{Pe as Pe32, PeFile as PeFile32};
use pelite::pe64::{Pe as Pe64, PeFile as PeFile64};
use pelite::resources::version_info::VersionInfo;
use pelite::FileMap;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlatformSource {
    Local,
    Steam,
    Epic,
    Gog,
    ManagedBody,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PeMetadata {
    pub company_name: Option<String>,
    pub product_name: Option<String>,
    pub file_description: Option<String>,
    pub original_filename: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecutableCandidate {
    pub relative_path: PathBuf,
    pub score: i32,
    pub file_size: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveredGame {
    pub install_root: PathBuf,
    pub display_name: String,
    pub executable_rel: PathBuf,
    pub platform_source: PlatformSource,
    pub platform_app_id: Option<String>,
    pub pe_metadata: Option<PeMetadata>,
    pub candidates: Vec<ExecutableCandidate>,
}

const EXCLUDED_EXE_PATTERNS: &[&str] = &[
    "unitycrashhandler",
    "crashreportclient",
    "crashreporter",
    "bugsplat",
    "unins",
    "uninstall",
    "setup",
    "install",
    "redist",
    "vcredist",
    "dxsetup",
    "ue4prereq",
    "ueprereq",
    "easyanticheat",
    "battleye",
    "zfgamebrowser",
    "cefprocess",
    "notification_helper",
    "7z",
];

/// 零拷贝扫描任意目录：支持 Steam `steamapps` 库目录，或直接扫描单个/多个本地游戏目录。
pub fn discover_games_in_dir(root: &Path) -> Result<Vec<DiscoveredGame>, RuleEngineError> {
    if !root.is_dir() {
        return Err(RuleEngineError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("扫描目录不存在：{}", root.display()),
        )));
    }

    // 1. 检测是否是 Steam `steamapps` 根（或包含 `steamapps` 子目录）
    let steamapps = if root.join("steamapps").is_dir() {
        Some(root.join("steamapps"))
    } else if root
        .file_name()
        .and_then(|n| n.to_str())
        .map(|n| n.eq_ignore_ascii_case("steamapps"))
        .unwrap_or(false)
    {
        Some(root.to_path_buf())
    } else {
        None
    };

    if let Some(sa) = steamapps {
        let steam_games = discover_steamapps(&sa)?;
        if !steam_games.is_empty() {
            return Ok(steam_games);
        }
    }

    // 2. 如果当前目录自身就是一个游戏目录（直接包含高分主程序）
    if let Some(single) = inspect_single_game_dir(root, None, None)? {
        return Ok(vec![single]);
    }

    // 3. 否则将一层子目录视为多游戏合集根逐个探查
    let mut found = Vec::new();
    for entry in fs::read_dir(root)?.flatten() {
        let sub = entry.path();
        if !sub.is_dir() {
            continue;
        }
        if let Some(game) = inspect_single_game_dir(&sub, None, None)? {
            found.push(game);
        }
    }
    found.sort_by(|a, b| a.display_name.cmp(&b.display_name));
    Ok(found)
}

pub fn inspect_single_game_dir(
    install_root: &Path,
    override_name: Option<String>,
    override_steam_id: Option<String>,
) -> Result<Option<DiscoveredGame>, RuleEngineError> {
    let candidates = rank_executables(install_root);
    let Some(best) = candidates.first() else {
        return Ok(None);
    };
    let exe_abs = install_root.join(&best.relative_path);
    let pe_metadata = extract_pe_version_info(&exe_abs);

    let (platform_source, platform_app_id) = detect_platform_ids(install_root, override_steam_id);

    let dir_name = install_root
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let exe_stem = best
        .relative_path
        .file_stem()
        .and_then(|n| n.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty() && !is_generic_engine_product(s))
        .map(ToString::to_string);

    let display_name = override_name
        .or_else(|| {
            pe_metadata
                .as_ref()
                .and_then(|p| p.product_name.clone())
                .filter(|s| !s.is_empty() && !is_generic_engine_product(s))
        })
        .or_else(|| {
            // 若外层目录名本身可读且非 UUID/随机哈希（例如用户已命名的中文目录「救生员狂热」），优先沿用；
            // 若外层目录是旧版托管库 UUID（如 `a4a0d666-946a-...`），优先用引擎产物名或 .exe 名称！
            dir_name.clone().filter(|d| !looks_like_opaque_folder_id(d))
        })
        .or_else(|| extract_engine_display_name(install_root))
        .or(exe_stem)
        .or(dir_name)
        .unwrap_or_else(|| "Unknown Game".to_string());

    Ok(Some(DiscoveredGame {
        install_root: install_root.to_path_buf(),
        display_name,
        executable_rel: best.relative_path.clone(),
        platform_source,
        platform_app_id,
        pe_metadata,
        candidates,
    }))
}

fn discover_steamapps(steamapps: &Path) -> Result<Vec<DiscoveredGame>, RuleEngineError> {
    let mut results = Vec::new();
    for entry in fs::read_dir(steamapps)?.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with("appmanifest_") || !name.ends_with(".acf") {
            continue;
        }
        let Ok(content) = fs::read_to_string(&path) else {
            continue;
        };
        let app_id = parse_vdf_kv(&content, "appid");
        let game_name = parse_vdf_kv(&content, "name");
        let install_dir = parse_vdf_kv(&content, "installdir");
        let Some(install_dir) = install_dir else {
            continue;
        };
        let full_dir = steamapps.join("common").join(&install_dir);
        if !full_dir.is_dir() {
            continue;
        }
        if let Some(mut discovered) = inspect_single_game_dir(&full_dir, game_name, app_id)? {
            discovered.platform_source = PlatformSource::Steam;
            results.push(discovered);
        }
    }
    results.sort_by(|a, b| a.display_name.cmp(&b.display_name));
    Ok(results)
}

fn detect_platform_ids(
    install_root: &Path,
    override_steam_id: Option<String>,
) -> (PlatformSource, Option<String>) {
    if let Some(id) = override_steam_id.filter(|s| !s.trim().is_empty()) {
        return (PlatformSource::Steam, Some(id));
    }

    // 检查 steam_appid.txt
    for candidate in [
        install_root.join("steam_appid.txt"),
        install_root.join("steam_settings").join("steam_appid.txt"),
    ] {
        if let Ok(text) = fs::read_to_string(&candidate) {
            if let Some(id) = text
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty() && l.bytes().all(|b| b.is_ascii_digit()))
            {
                return (PlatformSource::Steam, Some(id.to_string()));
            }
        }
    }

    // 检查 GOG `goggame-<id>.info`
    if let Ok(entries) = fs::read_dir(install_root) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if let Some(rest) = name.strip_prefix("goggame-") {
                if let Some(id) = rest.strip_suffix(".info") {
                    if !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) {
                        return (PlatformSource::Gog, Some(id.to_string()));
                    }
                }
            }
        }
    }

    (PlatformSource::Local, None)
}

pub fn rank_executables(install_root: &Path) -> Vec<ExecutableCandidate> {
    let dir_name_lower = install_root
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    let mut list = Vec::new();
    for entry in WalkDir::new(install_root)
        .max_depth(4)
        .follow_links(false)
        .into_iter()
        .flatten()
    {
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path();
        let is_exe = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("exe"))
            .unwrap_or(false);
        if !is_exe {
            continue;
        }
        let Ok(rel) = path.strip_prefix(install_root) else {
            continue;
        };
        let stem_lower = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let rel_lower = rel.to_string_lossy().replace('\\', "/").to_ascii_lowercase();
        let file_size = entry.metadata().map(|m| m.len()).unwrap_or(0);

        let mut score = 50i32;
        if EXCLUDED_EXE_PATTERNS.iter().any(|p| stem_lower.contains(p)) {
            score -= 100;
        }
        let depth = rel.components().count();
        if depth == 1 {
            score += 25;
        } else if depth == 2 {
            score += 10;
        } else {
            score -= (depth as i32 - 2) * 8;
        }
        if rel_lower.contains("binaries/win64") && stem_lower.contains("shipping") {
            score += 40;
        }
        if !dir_name_lower.is_empty()
            && (dir_name_lower.contains(&stem_lower) || stem_lower.contains(&dir_name_lower))
        {
            score += 20;
        }
        if file_size >= 1024 * 1024 {
            score += 10;
        } else if file_size < 128 {
            score -= 15;
        }

        list.push(ExecutableCandidate {
            relative_path: rel.to_path_buf(),
            score,
            file_size,
        });
    }

    list.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then(b.file_size.cmp(&a.file_size))
            .then(a.relative_path.cmp(&b.relative_path))
    });
    list
}

/// 解析 Windows PE (32/64-bit) 的 VersionInfo 元数据（纯只读内存映射，绝不执行目标程序）
pub fn extract_pe_version_info(exe_path: &Path) -> Option<PeMetadata> {
    let map = FileMap::open(exe_path).ok()?;
    let bytes = map.as_ref();

    let version_info = if let Ok(pe64) = PeFile64::from_bytes(bytes) {
        pe64.resources().ok()?.version_info().ok()?
    } else if let Ok(pe32) = PeFile32::from_bytes(bytes) {
        pe32.resources().ok()?.version_info().ok()?
    } else {
        return None;
    };

    Some(read_version_strings(&version_info))
}

fn read_version_strings(vi: &VersionInfo<'_>) -> PeMetadata {
    let mut meta = PeMetadata::default();
    let langs = vi.translation();
    let Some(&lang) = langs.first() else {
        return meta;
    };
    vi.strings(lang, |key, value| {
        let val = value.trim();
        if val.is_empty() {
            return;
        }
        match key {
            "CompanyName" => meta.company_name = Some(val.to_string()),
            "ProductName" => meta.product_name = Some(val.to_string()),
            "FileDescription" => meta.file_description = Some(val.to_string()),
            "OriginalFilename" => meta.original_filename = Some(val.to_string()),
            _ => {}
        }
    });
    meta
}

fn parse_vdf_kv(content: &str, key: &str) -> Option<String> {
    let key_pattern = format!("\"{}\"", key.to_ascii_lowercase());
    for line in content.lines() {
        let trimmed = line.trim();
        let lower = trimmed.to_ascii_lowercase();
        if !lower.starts_with(&key_pattern) {
            continue;
        }
        let rest = trimmed[key_pattern.len()..].trim();
        if rest.starts_with('"') && rest.ends_with('"') && rest.len() >= 2 {
            return Some(rest[1..rest.len() - 1].to_string());
        }
    }
    None
}

/// 识别旧版托管库 UUID 目录（如 `a4a0d666-946a-4aa3-82b3-a8e1dffc6c30`）或纯 16 进制长哈希目录名
fn looks_like_opaque_folder_id(name: &str) -> bool {
    let s = name.trim();
    if s.len() == 36 {
        let bytes = s.as_bytes();
        let hyphen_ok = bytes[8] == b'-' && bytes[13] == b'-' && bytes[18] == b'-' && bytes[23] == b'-';
        let hex_ok = bytes
            .iter()
            .enumerate()
            .all(|(i, b)| matches!(i, 8 | 13 | 18 | 23) || b.is_ascii_hexdigit());
        if hyphen_ok && hex_ok {
            return true;
        }
    }
    s.len() >= 16 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn extract_engine_display_name(install_root: &Path) -> Option<String> {
    // 1. Unity `*_Data/globalgamemanagers`
    if let Some(ggm) = WalkDir::new(install_root)
        .max_depth(2)
        .follow_links(false)
        .into_iter()
        .flatten()
        .find(|e| {
            e.file_type().is_file()
                && e.file_name()
                    .to_str()
                    .is_some_and(|n| n.eq_ignore_ascii_case("globalgamemanagers"))
                && e.path()
                    .parent()
                    .and_then(|p| p.file_name())
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.to_ascii_lowercase().ends_with("_data"))
        })
    {
        if let Ok(meta) = fs::metadata(ggm.path()) {
            if meta.len() <= 16 * 1024 * 1024 {
                if let Ok(bytes) = fs::read(ggm.path()) {
                    if let Some((_, product)) = parse_unity_company_product(&bytes) {
                        if !product.is_empty() && !is_generic_engine_product(&product) {
                            return Some(product);
                        }
                    }
                }
            }
        }
    }

    // 2. RPG Maker MV/MZ `System.json`
    for sys in [
        install_root.join("data").join("System.json"),
        install_root.join("www").join("data").join("System.json"),
    ] {
        if sys.is_file() {
            if let Ok(bytes) = fs::read(&sys) {
                if let Ok(val) = serde_json::from_slice::<serde_json::Value>(&bytes) {
                    if let Some(title) = val
                        .get("gameTitle")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        return Some(title.to_string());
                    }
                }
            }
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::{derive_game_identity, IdentityBasis, IdentityProbeInput};

    #[test]
    fn generic_tyranoproject_pe_falls_back_to_exe_stem_for_both_display_name_and_game_id() {
        assert!(is_generic_engine_product("tyranoproject"));
        assert!(looks_like_opaque_folder_id(
            "ba5669a6-e0fa-4b2e-bc28-b5e9423a4c3a"
        ));

        let pe = PeMetadata {
            product_name: Some("tyranoproject".to_string()),
            company_name: None,
            file_description: Some("tyranoproject".to_string()),
            original_filename: Some("tyranoproject.exe".to_string()),
        };
        let dir_name = Some("ba5669a6-e0fa-4b2e-bc28-b5e9423a4c3a".to_string());
        let exe_stem = Some("人妻LovelyMoment".to_string());
        let display_name = pe
            .product_name
            .clone()
            .filter(|s| !s.is_empty() && !is_generic_engine_product(s))
            .or_else(|| dir_name.clone().filter(|d| !looks_like_opaque_folder_id(d)))
            .or(exe_stem)
            .unwrap();
        assert_eq!(display_name, "人妻LovelyMoment");

        let fp = derive_game_identity(&IdentityProbeInput {
            install_root: Path::new(r"E:\GameSaverGames\games\ba5669a6-e0fa-4b2e-bc28-b5e9423a4c3a"),
            executable_rel: Path::new("人妻LovelyMoment.exe"),
            display_name: &display_name,
            platform_source: PlatformSource::Local,
            platform_app_id: None,
            pe_metadata: Some(&pe),
        });
        assert_eq!(fp.basis, IdentityBasis::NormalizedTitle);
        assert!(fp.game_id.starts_with("lovelymoment-"), "got {}", fp.game_id);
    }
}
