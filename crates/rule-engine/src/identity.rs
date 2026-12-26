use crate::discovery::{extract_pe_version_info, PeMetadata, PlatformSource};
use crate::plugins::parse_unity_company_product;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;
use walkdir::WalkDir;

const MAX_META_FILE_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IdentityBasis {
    SteamAppId,
    GogAppId,
    EpicAppId,
    DlsiteWorkCode,
    UnityProduct,
    RpgmSystem,
    RenpyOptions,
    GodotConfig,
    PackageJsonName,
    PeProductInfo,
    NormalizedTitle,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GameIdentityFingerprint {
    pub game_id: String,
    pub basis: IdentityBasis,
    pub basis_detail: String,
}

#[derive(Debug, Clone)]
pub struct IdentityProbeInput<'a> {
    pub install_root: &'a Path,
    pub executable_rel: &'a Path,
    pub display_name: &'a str,
    pub platform_source: PlatformSource,
    pub platform_app_id: Option<&'a str>,
    pub pe_metadata: Option<&'a PeMetadata>,
}

/// 三层确定性游戏唯一标识生成器（零随机 UUID，跨机一致、剥离版本号、支持中日韩标题且永不撞车）：
/// 1. Tier 1：权威平台/作品编号（Steam AppID / GOG / Epic / DLsite RJ·VJ·BJ 号）；
/// 2. Tier 2：引擎内部稳定元数据（Unity globalgamemanagers / RPG Maker System.json / Ren'Py / Godot / NW.js / PE ProductName）；
/// 3. Tier 3：剥离版本号与打包标签后的完整 Unicode 标题 + 确定性 BLAKE3 短哈希。
pub fn derive_game_identity(input: &IdentityProbeInput<'_>) -> GameIdentityFingerprint {
    // --- Tier 1: 权威平台编号 ---
    if let Some(app_id) = input
        .platform_app_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let clean_id = sanitize_id_token(app_id);
        match input.platform_source {
            PlatformSource::Steam if !clean_id.is_empty() => {
                return GameIdentityFingerprint {
                    game_id: format!("steam-{clean_id}"),
                    basis: IdentityBasis::SteamAppId,
                    basis_detail: format!("Steam AppID {app_id}"),
                };
            }
            PlatformSource::Gog if !clean_id.is_empty() => {
                return GameIdentityFingerprint {
                    game_id: format!("gog-{clean_id}"),
                    basis: IdentityBasis::GogAppId,
                    basis_detail: format!("GOG ID {app_id}"),
                };
            }
            PlatformSource::Epic if !clean_id.is_empty() => {
                return GameIdentityFingerprint {
                    game_id: format!("epic-{clean_id}"),
                    basis: IdentityBasis::EpicAppId,
                    basis_detail: format!("Epic AppID {app_id}"),
                };
            }
            _ => {}
        }
    }

    // DLsite / 同人作品编号（RJ/VJ/BJ + 6~8 位数字）
    let dir_name = input
        .install_root
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    if let Some(code) = extract_dlsite_work_code(input.display_name)
        .or_else(|| extract_dlsite_work_code(dir_name))
    {
        return GameIdentityFingerprint {
            game_id: format!("dlsite-{}", code.to_ascii_lowercase()),
            basis: IdentityBasis::DlsiteWorkCode,
            basis_detail: format!("作品编号 {code}"),
        };
    }

    // --- Tier 2: 引擎内部固有标识（不受外层文件夹改名或版本号升级影响）---
    if let Some(fp) = probe_unity_identity(input.install_root) {
        return fp;
    }
    if let Some(fp) = probe_rpgm_identity(input.install_root) {
        return fp;
    }
    if let Some(fp) = probe_renpy_identity(input.install_root) {
        return fp;
    }
    if let Some(fp) = probe_godot_identity(input.install_root) {
        return fp;
    }
    if let Some(fp) = probe_package_json_identity(input.install_root) {
        return fp;
    }
    if let Some(fp) = probe_pe_identity(input) {
        return fp;
    }

    // --- Tier 3: 清洗版本号与标签后的完整 Unicode 标题 + 确定性 BLAKE3 哈希 ---
    let cleaned = strip_title_noise(input.display_name);
    let basis_title = if cleaned.is_empty() {
        let from_dir = strip_title_noise(dir_name);
        if from_dir.is_empty() {
            input.display_name.trim().to_string()
        } else {
            from_dir
        }
    } else {
        cleaned
    };
    let canonical_key = canonical_unicode_key(&basis_title);
    let fallback_key = if canonical_key.is_empty() {
        input.executable_rel.to_string_lossy().to_ascii_lowercase()
    } else {
        canonical_key
    };
    let game_id = format_hashed_id("game", &basis_title, &format!("title:{fallback_key}"));
    GameIdentityFingerprint {
        game_id,
        basis: IdentityBasis::NormalizedTitle,
        basis_detail: format!("规范化标题指纹「{basis_title}」"),
    }
}

pub fn extract_dlsite_work_code(raw: &str) -> Option<String> {
    let re = Regex::new(r"(?i)(?:^|[^a-z0-9])((?:rj|vj|bj)\d{6,8})(?:[^a-z0-9]|$)").ok()?;
    re.captures(raw)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_ascii_uppercase())
}

/// 剥离常见汉化/打包标签及版本号后缀（如 `[汉化]`、`【步兵】`、`v1.23`、`_1.5`、`Ver.2.1.5`），
/// 但保留续作整数编号（如 `强行枕营业！2` 中的 `2`），确保同作升级不改 ID、续作不与前作混淆。
pub fn strip_title_noise(raw: &str) -> String {
    let mut s = raw.trim().to_string();

    // 1. 剥离前缀/后缀中的方括号/全角方括号打包标签，如 `[官中]`、`【汉化】`、`[v1.5]`
    if let Ok(bracket_re) = Regex::new(r"^(?:\s*[\[\(【（][^\]\)】）]{1,32}[\]\)】）]\s*)+") {
        let stripped = bracket_re.replace(&s, "").trim().to_string();
        if !stripped.is_empty() {
            s = stripped;
        }
    }
    if let Ok(tail_tag_re) = Regex::new(
        r"(?i)(?:\s*[\[\(【（](?:v(?:er)?\.?\s*\d[\w\.\-]*|build\s*\d+|steam|gog|pc|cn|chs|cht|jp|en|汉化|官中|中文|步兵|完整版|硬盘版|免安装)[^\]\)】）]*[\]\)】）]\s*)+$",
    ) {
        let stripped = tail_tag_re.replace(&s, "").trim().to_string();
        if !stripped.is_empty() {
            s = stripped;
        }
    }

    // 2. 剥离末尾版本号：`v1.23` / `Ver.2.1.5` / `_1.5` / `Build 1234` / `r12`（不误删单独续作数字如 `2`）
    if let Ok(ver_re) = Regex::new(
        r"(?i)[\s_\-\.]+(?:(?:v|ver|version)[\s_\-\.]*\d+(?:\.\d+)*[a-z]?|build[\s_\-\.]*\d+|\d+\.\d+(?:\.\d+)*[a-z]?)(?:[\s_\-\.]*(?:final|fix\d*|hotfix\d*|beta\d*|alpha\d*|demo))?$",
    ) {
        loop {
            let next = ver_re.replace(&s, "").trim().to_string();
            if next.is_empty() || next == s {
                break;
            }
            s = next;
        }
    }

    s.trim_matches(|c: char| matches!(c, ' ' | '\t' | '_' | '-' | '.'))
        .to_string()
}

fn probe_unity_identity(install_root: &Path) -> Option<GameIdentityFingerprint> {
    let ggm_path = WalkDir::new(install_root)
        .max_depth(2)
        .follow_links(false)
        .into_iter()
        .flatten()
        .find(|e| {
            e.file_type().is_file()
                && e.file_name().to_str().is_some_and(|n| {
                    n.eq_ignore_ascii_case("globalgamemanagers")
                        || n.eq_ignore_ascii_case("maindata")
                })
                && e.path()
                    .parent()
                    .and_then(|p| p.file_name())
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.to_ascii_lowercase().ends_with("_data"))
        })?
        .into_path();

    let bytes = read_bounded(&ggm_path)?;
    let (company, product) = parse_unity_company_product(&bytes)?;
    let clean_product = strip_title_noise(&product);
    let effective_product = if clean_product.is_empty() {
        product.clone()
    } else {
        clean_product
    };
    if is_generic_engine_product(&effective_product) {
        return None;
    }
    let key = format!(
        "unity:{}:{}",
        canonical_unicode_key(&company),
        canonical_unicode_key(&effective_product)
    );
    Some(GameIdentityFingerprint {
        game_id: format_hashed_id("unity", &effective_product, &key),
        basis: IdentityBasis::UnityProduct,
        basis_detail: format!("Unity 产物 {company}/{product}"),
    })
}

fn probe_rpgm_identity(install_root: &Path) -> Option<GameIdentityFingerprint> {
    let sys_path = [
        install_root.join("data").join("System.json"),
        install_root.join("www").join("data").join("System.json"),
    ]
    .into_iter()
    .find(|p| p.is_file())?;

    let bytes = read_bounded(&sys_path)?;
    let val: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    let title = val
        .get("gameTitle")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(strip_title_noise)
        .filter(|s| !s.is_empty());
    let mz_id = val
        .pointer("/advanced/gameId")
        .and_then(|v| v.as_u64())
        .filter(|&n| n > 0);

    let (label, key_payload) = match (title, mz_id) {
        (Some(t), Some(id)) => (
            t.clone(),
            format!("rpgm:{id}:{}", canonical_unicode_key(&t)),
        ),
        (Some(t), None) => (t.clone(), format!("rpgm:{}", canonical_unicode_key(&t))),
        (None, Some(id)) => (format!("rpgm-{id}"), format!("rpgm-id:{id}")),
        (None, None) => return None,
    };

    Some(GameIdentityFingerprint {
        game_id: format_hashed_id("rpgm", &label, &key_payload),
        basis: IdentityBasis::RpgmSystem,
        basis_detail: format!("RPG Maker 工程「{label}」"),
    })
}

fn probe_renpy_identity(install_root: &Path) -> Option<GameIdentityFingerprint> {
    let opts = install_root.join("game").join("options.rpy");
    if !opts.is_file() {
        return None;
    }
    let text = String::from_utf8_lossy(&read_bounded(&opts)?).into_owned();
    let save_dir_re = Regex::new(r#"config\.save_directory\s*=\s*['"]([^'"]+)['"]"#).ok()?;
    let name_re = Regex::new(r#"config\.name\s*=\s*(?:_\()?['"]([^'"]+)['"]"#).ok()?;
    let raw = save_dir_re
        .captures(&text)
        .or_else(|| name_re.captures(&text))
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().trim().to_string())
        .filter(|s| !s.is_empty())?;
    let clean = strip_title_noise(&raw);
    let key = format!("renpy:{}", canonical_unicode_key(&clean));
    Some(GameIdentityFingerprint {
        game_id: format_hashed_id("renpy", &clean, &key),
        basis: IdentityBasis::RenpyOptions,
        basis_detail: format!("Ren'Py 存档标识「{raw}」"),
    })
}

fn probe_godot_identity(install_root: &Path) -> Option<GameIdentityFingerprint> {
    let cfg = install_root.join("project.godot");
    if !cfg.is_file() {
        return None;
    }
    let text = String::from_utf8_lossy(&read_bounded(&cfg)?).into_owned();
    let name_re = Regex::new(r#"(?m)^\s*config/name\s*=\s*"([^"]+)""#).ok()?;
    let raw = name_re
        .captures(&text)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().trim().to_string())
        .filter(|s| !s.is_empty())?;
    let clean = strip_title_noise(&raw);
    let key = format!("godot:{}", canonical_unicode_key(&clean));
    Some(GameIdentityFingerprint {
        game_id: format_hashed_id("godot", &clean, &key),
        basis: IdentityBasis::GodotConfig,
        basis_detail: format!("Godot 项目「{raw}」"),
    })
}

fn probe_package_json_identity(install_root: &Path) -> Option<GameIdentityFingerprint> {
    let pkg = [
        install_root.join("package.json"),
        install_root.join("resources").join("app").join("package.json"),
    ]
    .into_iter()
    .find(|p| p.is_file())?;
    let val: serde_json::Value = serde_json::from_slice(&read_bounded(&pkg)?).ok()?;
    let name = val
        .get("name")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty() && !is_generic_engine_product(s))?;
    let clean = strip_title_noise(name);
    let key = format!("nwjs:{}", canonical_unicode_key(&clean));
    Some(GameIdentityFingerprint {
        game_id: format_hashed_id("nwjs", &clean, &key),
        basis: IdentityBasis::PackageJsonName,
        basis_detail: format!("package.json「{name}」"),
    })
}

fn probe_pe_identity(input: &IdentityProbeInput<'_>) -> Option<GameIdentityFingerprint> {
    let owned_pe;
    let pe = match input.pe_metadata {
        Some(p) => p,
        None => {
            owned_pe = extract_pe_version_info(&input.install_root.join(input.executable_rel))?;
            &owned_pe
        }
    };
    let product = pe
        .product_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !is_generic_engine_product(s))?;
    let clean = strip_title_noise(product);
    if clean.is_empty() {
        return None;
    }
    let company = pe.company_name.as_deref().unwrap_or("").trim();
    let key = format!(
        "pe:{}:{}",
        canonical_unicode_key(company),
        canonical_unicode_key(&clean)
    );
    Some(GameIdentityFingerprint {
        game_id: format_hashed_id("pe", &clean, &key),
        basis: IdentityBasis::PeProductInfo,
        basis_detail: format!("PE 产品标识「{product}」"),
    })
}

fn read_bounded(path: &Path) -> Option<Vec<u8>> {
    let meta = fs::metadata(path).ok()?;
    if meta.len() > MAX_META_FILE_BYTES {
        return None;
    }
    fs::read(path).ok()
}

fn canonical_unicode_key(raw: &str) -> String {
    raw.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect()
}

fn sanitize_id_token(raw: &str) -> String {
    raw.chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// 生成可读且确定性防撞车 ID：
/// - 若标题含有效 ASCII 英文词（≥2 个字母），格式为 `<ascii-slug>-<hash8>`（如 `black-market-a1b2c3d4`）；
/// - 若为纯中日韩或数字标题，格式为 `<prefix>-<hash10>`（如 `game-9f3c2a1e4b`），绝不退化为 `1-5` 或随机 UUID。
fn format_hashed_id(prefix: &str, label: &str, hash_input: &str) -> String {
    let digest = blake3::hash(hash_input.as_bytes()).to_hex().to_string();
    let ascii_letters = label.chars().filter(|c| c.is_ascii_alphabetic()).count();
    if ascii_letters >= 2 {
        let raw: String = label
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_ascii_lowercase()
                } else {
                    '-'
                }
            })
            .collect();
        let slug: String = raw
            .split('-')
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("-");
        let trimmed: String = slug.chars().take(36).collect();
        let trimmed = trimmed.trim_end_matches('-');
        if !trimmed.is_empty() {
            return format!("{trimmed}-{}", &digest[..8]);
        }
    }
    format!("{prefix}-{}", &digest[..10])
}

pub(crate) fn is_generic_engine_product(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "game"
            | "app"
            | "application"
            | "defaultcompany"
            | "unity"
            | "unityplayer"
            | "unity game"
            | "my project"
            | "new unity project"
            | "untitled"
            | "project"
            | "sample"
            | "template"
            | "unrealengine"
            | "unreal engine"
            | "unreal engine 4"
            | "unreal engine 5"
            | "ue4"
            | "ue5"
            | "launcher"
            | "bootstrap"
            | "bootstrappackagedgame"
            | "nwjs"
            | "nw.js"
            | "nwjs app"
            | "electron"
            | "electron app"
            | "tyranoproject"
            | "tyranoscript"
            | "tyranobuilder"
            | "tyrano"
            | "kirikiri"
            | "krkr"
            | "krkr2"
            | "krkrz"
            | "tvp"
            | "kag"
            | "kag3"
            | "wolf rpg"
            | "wolf rpg editor"
            | "wolfrpg"
            | "bgi"
            | "ethornell"
            | "yu-ris"
            | "artemis"
            | "artemis engine"
            | "catsystem2"
            | "cat system"
            | "naninovel"
            | "utage"
            | "live2d"
            | "rpgmv"
            | "rpgmz"
            | "rpg maker mv"
            | "rpg maker mz"
            | "renpy"
            | "godot"
            | "godot engine"
            | "windows"
            | "microsoft"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use tempfile::TempDir;

    #[test]
    fn cjk_versioned_titles_never_collide_never_use_random_uuid_and_survive_minor_upgrades() {
        let tmp = TempDir::new().unwrap();
        let dir_a = tmp.path().join("救生员狂热_1.5");
        let dir_a_v2 = tmp.path().join("[汉化]救生员狂热 v1.6");
        let dir_b = tmp.path().join("地牢冒险_1.5");
        let dir_seq1 = tmp.path().join("强行枕营业！");
        let dir_seq2 = tmp.path().join("强行枕营业！2");
        for d in [&dir_a, &dir_a_v2, &dir_b, &dir_seq1, &dir_seq2] {
            fs::create_dir_all(d).unwrap();
        }

        let probe = |dir: &Path, name: &str| {
            derive_game_identity(&IdentityProbeInput {
                install_root: dir,
                executable_rel: Path::new("Game.exe"),
                display_name: name,
                platform_source: PlatformSource::Local,
                platform_app_id: None,
                pe_metadata: None,
            })
        };

        let id_a1 = probe(&dir_a, "救生员狂热_1.5");
        let id_a2 = probe(&dir_a_v2, "[汉化]救生员狂热 v1.6");
        let id_b = probe(&dir_b, "地牢冒险_1.5");
        let id_seq1 = probe(&dir_seq1, "强行枕营业！");
        let id_seq2 = probe(&dir_seq2, "强行枕营业！2");

        // 同作跨版本 + 汉化标签必须稳定生成完全相同的确定性 ID
        assert_eq!(id_a1.game_id, id_a2.game_id);
        assert_eq!(id_a1.basis, IdentityBasis::NormalizedTitle);
        assert!(id_a1.game_id.starts_with("game-"), "got {}", id_a1.game_id);
        // 不同中文游戏哪怕同版本号 1.5 也绝不得撞车
        assert_ne!(id_a1.game_id, id_b.game_id);
        // 续作编号 `2` 保留，不与前作混淆
        assert_ne!(id_seq1.game_id, id_seq2.game_id);
    }

    #[test]
    fn prefers_platform_dlsite_and_engine_metadata_over_folder_renames() {
        let tmp = TempDir::new().unwrap();

        // 1. Steam AppID 优先
        let steam = derive_game_identity(&IdentityProbeInput {
            install_root: tmp.path(),
            executable_rel: Path::new("Probably Stolen.exe"),
            display_name: "Probably Stolen",
            platform_source: PlatformSource::Steam,
            platform_app_id: Some("4348910"),
            pe_metadata: None,
        });
        assert_eq!(steam.game_id, "steam-4348910");
        assert_eq!(steam.basis, IdentityBasis::SteamAppId);

        // 2. DLsite RJ 编号优先（即使两台机器目录改名/换版本）
        let rj1 = derive_game_identity(&IdentityProbeInput {
            install_root: &PathBuf::from(r"D:\Games\[官中]RJ01234567_v1.0"),
            executable_rel: Path::new("Game.exe"),
            display_name: "[官中]RJ01234567_v1.0",
            platform_source: PlatformSource::Local,
            platform_app_id: None,
            pe_metadata: None,
        });
        let rj2 = derive_game_identity(&IdentityProbeInput {
            install_root: &PathBuf::from(r"E:\H-Game\rj01234567_final"),
            executable_rel: Path::new("Game.exe"),
            display_name: "完全不同的自定义名字",
            platform_source: PlatformSource::Local,
            platform_app_id: None,
            pe_metadata: None,
        });
        assert_eq!(rj1.game_id, "dlsite-rj01234567");
        assert_eq!(rj1.game_id, rj2.game_id);
        assert_eq!(rj1.basis, IdentityBasis::DlsiteWorkCode);

        // 3. RPG Maker MZ System.json 内部 gameId + gameTitle 不受外层目录名影响
        let rpgm_a = tmp.path().join("PC_A_Ver1.0");
        let rpgm_b = tmp.path().join("PC_B_汉化Ver1.2");
        for d in [&rpgm_a, &rpgm_b] {
            fs::create_dir_all(d.join("data")).unwrap();
            fs::write(
                d.join("data/System.json"),
                r#"{"gameTitle":"迷宫物语","advanced":{"gameId":778899}}"#,
            )
            .unwrap();
        }
        let fp_a = derive_game_identity(&IdentityProbeInput {
            install_root: &rpgm_a,
            executable_rel: Path::new("Game.exe"),
            display_name: "PC_A_Ver1.0",
            platform_source: PlatformSource::Local,
            platform_app_id: None,
            pe_metadata: None,
        });
        let fp_b = derive_game_identity(&IdentityProbeInput {
            install_root: &rpgm_b,
            executable_rel: Path::new("Game.exe"),
            display_name: "PC_B_汉化Ver1.2",
            platform_source: PlatformSource::Local,
            platform_app_id: None,
            pe_metadata: None,
        });
        assert_eq!(fp_a.basis, IdentityBasis::RpgmSystem);
        assert_eq!(fp_a.game_id, fp_b.game_id);
    }

    #[test]
    fn generic_tyrano_and_vn_engine_pe_product_names_never_collide_across_games() {
        let tmp = TempDir::new().unwrap();
        let dir_a = tmp.path().join("game_a");
        let dir_b = tmp.path().join("game_b");
        fs::create_dir_all(&dir_a).unwrap();
        fs::create_dir_all(&dir_b).unwrap();

        let tyrano_pe = PeMetadata {
            product_name: Some("tyranoproject".to_string()),
            company_name: None,
            file_description: Some("tyranoproject".to_string()),
            original_filename: Some("tyranoproject.exe".to_string()),
        };

        let fp_a = derive_game_identity(&IdentityProbeInput {
            install_root: &dir_a,
            executable_rel: Path::new("人妻LovelyMoment.exe"),
            display_name: "人妻LovelyMoment",
            platform_source: PlatformSource::Local,
            platform_app_id: None,
            pe_metadata: Some(&tyrano_pe),
        });
        let fp_b = derive_game_identity(&IdentityProbeInput {
            install_root: &dir_b,
            executable_rel: Path::new("另一款Tyrano作品.exe"),
            display_name: "另一款Tyrano作品",
            platform_source: PlatformSource::Local,
            platform_app_id: None,
            pe_metadata: Some(&tyrano_pe),
        });

        assert_eq!(fp_a.basis, IdentityBasis::NormalizedTitle);
        assert_eq!(fp_b.basis, IdentityBasis::NormalizedTitle);
        assert!(
            !fp_a.game_id.starts_with("tyranoproject"),
            "must not collapse onto generic engine id: {}",
            fp_a.game_id
        );
        assert!(fp_a.game_id.starts_with("lovelymoment-"), "got {}", fp_a.game_id);
        assert_ne!(fp_a.game_id, fp_b.game_id);
    }
}
