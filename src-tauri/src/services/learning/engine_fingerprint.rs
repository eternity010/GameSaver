//! 本地游戏引擎指纹识别。
//!
//! 职责刻意收窄为「零权限、确定性的扫描根定位」：只采信游戏本体明确声明的文本元数据或
//! 确定性引擎目录布局，绝不做模糊猜名、绝不解析大型二进制封包（`.pck`/`.xp3`/`.pak`）。
//! 命中的扫描根统一交由 `save_learning_service` 走既有快照与推断管线，保持单一证据口径。

use crate::domain::SaveRootType;
use crate::services::learning::unity_player_prefs::{read_unity_app_info, read_unity_app_info_file};
use std::{
    env,
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
};

const MAX_ENGINE_CONFIG_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Default)]
pub(crate) struct KnownEnvRoots {
    pub local_low: Option<PathBuf>,
    pub local_app_data: Option<PathBuf>,
    pub app_data: Option<PathBuf>,
}

impl KnownEnvRoots {
    pub(crate) fn from_system() -> Self {
        Self {
            local_low: env::var_os("USERPROFILE")
                .map(|profile| PathBuf::from(profile).join("AppData").join("LocalLow")),
            local_app_data: env::var_os("LOCALAPPDATA").map(PathBuf::from),
            app_data: env::var_os("APPDATA").map(PathBuf::from),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EngineKind {
    Unity,
    Unreal,
    RenPy,
    RpgMaker,
    Godot,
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

pub(crate) fn detect_engine_fingerprint(
    managed_path: &Path,
    executable_path: &Path,
    env: &KnownEnvRoots,
) -> Option<EngineFingerprint> {
    detect_unity(managed_path, executable_path, env)
        .or_else(|| detect_unreal(managed_path, executable_path, env))
        .or_else(|| detect_renpy(managed_path, env))
        .or_else(|| detect_rpg_maker(managed_path))
        .or_else(|| detect_godot(managed_path, env))
}

fn is_safe_single_segment(segment: &str) -> bool {
    !segment.is_empty()
        && !matches!(segment, "." | "..")
        && !segment.contains(['\\', '/', ':'])
        && !segment.chars().any(char::is_control)
        && segment.chars().count() <= 128
}

fn read_bounded_text(path: &Path, max_bytes: usize) -> Option<String> {
    let mut contents = String::new();
    File::open(path)
        .ok()?
        .take((max_bytes + 1) as u64)
        .read_to_string(&mut contents)
        .ok()?;
    if contents.len() > max_bytes {
        return None;
    }
    Some(contents)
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

        // 1. 直接指向主 exe
        let direct = detect_engine_fingerprint(&game, &game.join("Codename.exe"), &env_roots)
            .expect("should detect unity directly");
        assert_eq!(direct.engine, EngineKind::Unity);
        assert_eq!(
            direct.roots[0].physical_path,
            dir.path
                .join("LocalLow")
                .join("Studio Alpha")
                .join("幻夢テスト")
        );
        assert_eq!(direct.roots[0].root_type, SaveRootType::LocalLow);

        // 2. 启动程序选成了 Launcher.exe，唯一 *_Data/app.info 仍可回退命中
        let fallback = detect_engine_fingerprint(&game, &game.join("Launcher.exe"), &env_roots)
            .expect("should fall back to unique *_Data");
        assert_eq!(fallback.roots, direct.roots);

        // 3. 出现第二个 *_Data/app.info 时有歧义，必须拒绝猜测
        let second = game.join("Second_Data");
        fs::create_dir_all(&second).unwrap();
        fs::write(second.join("app.info"), "Other\nGame\n").unwrap();
        assert!(detect_engine_fingerprint(&game, &game.join("Launcher.exe"), &env_roots).is_none());
    }

    #[test]
    fn unity_rejects_malformed_or_traversal_app_info() {
        let dir = TempDirGuard::new("unity-bad");
        let game = dir.path.join("BadUnity");
        let data = game.join("Game_Data");
        fs::create_dir_all(&data).unwrap();
        fs::write(data.join("app.info"), "..\\Escape\nGame\n").unwrap();
        assert!(
            detect_engine_fingerprint(&game, &game.join("Game.exe"), &test_env(&dir.path)).is_none()
        );
    }

    #[test]
    fn unreal_locates_local_app_data_and_portable_save_games() {
        let dir = TempDirGuard::new("unreal");
        let game = dir.path.join("DisplayTitle");
        fs::create_dir_all(game.join("Engine").join("Binaries")).unwrap();
        fs::create_dir_all(game.join("ProjectNebula").join("Content").join("Paks")).unwrap();
        let env_roots = test_env(&dir.path);

        let fp = detect_engine_fingerprint(&game, &game.join("DisplayTitle.exe"), &env_roots)
            .expect("should detect unreal");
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
        assert_eq!(
            fp.roots[1].physical_path,
            game.join("ProjectNebula").join("Saved")
        );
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
        let fp = detect_engine_fingerprint(&game, &game.join("VisualNovel.exe"), &env_roots)
            .expect("should detect renpy");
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
    fn rpg_maker_and_godot_detect_deterministic_save_locations() {
        let dir = TempDirGuard::new("rm-godot");
        let env_roots = test_env(&dir.path);

        let mv = dir.path.join("RpgMV");
        fs::create_dir_all(mv.join("www").join("js")).unwrap();
        fs::write(mv.join("www").join("js").join("rpg_core.js"), "// mv").unwrap();
        let fp_mv = detect_engine_fingerprint(&mv, &mv.join("Game.exe"), &env_roots)
            .expect("should detect RPG Maker MV");
        assert_eq!(fp_mv.engine, EngineKind::RpgMaker);
        assert_eq!(fp_mv.roots[0].physical_path, mv.join("www").join("save"));

        let mz = dir.path.join("RpgMZ");
        fs::create_dir_all(mz.join("js")).unwrap();
        fs::write(mz.join("js").join("rmmz_core.js"), "// mz").unwrap();
        let fp_mz = detect_engine_fingerprint(&mz, &mz.join("Game.exe"), &env_roots)
            .expect("should detect RPG Maker MZ");
        assert_eq!(fp_mz.engine, EngineKind::RpgMaker);
        assert_eq!(fp_mz.roots[0].physical_path, mz.join("save"));

        let godot = dir.path.join("GodotGame");
        fs::create_dir_all(&godot).unwrap();
        fs::write(
            godot.join("project.godot"),
            "[application]\nconfig/name=\"FallbackName\"\nconfig/use_custom_user_dir=true\nconfig/custom_user_dir_name=\"CustomSaveDir\"\n",
        )
        .unwrap();
        let fp_godot = detect_engine_fingerprint(&godot, &godot.join("GodotGame.exe"), &env_roots)
            .expect("should detect Godot");
        assert_eq!(fp_godot.engine, EngineKind::Godot);
        assert_eq!(
            fp_godot.roots[0].physical_path,
            dir.path
                .join("AppData")
                .join("Godot")
                .join("app_userdata")
                .join("CustomSaveDir")
        );

        let plain = dir.path.join("PlainGame");
        fs::create_dir_all(&plain).unwrap();
        assert!(detect_engine_fingerprint(&plain, &plain.join("Game.exe"), &env_roots).is_none());
    }
}
