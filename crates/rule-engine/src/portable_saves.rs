use crate::model::{
    FileScopePolicy, FileScopeRule, SaveRuleDocument, ScopeRule, DEFAULT_MAX_FILE_BYTES,
    DEFAULT_MAX_FILE_COUNT,
};
use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::path::Path;
use walkdir::WalkDir;

const MAX_DIR_INSPECT_FILES: usize = 512;

/// 高语义确定性的游戏内相对存档子目录名（位于 `<gameRoot>/<dir>` 或 `<gameRoot>/*_Data/<dir>`）
const PRIMARY_RELATIVE_SAVE_DIRS: &[&str] = &[
    "gamesave",
    "gamesaves",
    "save",
    "saves",
    "savedata",
    "saveddata",
    "savegame",
    "savegames",
    "steamdata",
    "steam_data",
];

/// 次级通用目录名（含泛名 `userdata`/`profiles`）：仅在目录内直接检出强存档文件且无二进制/引擎资源时才纳入保护
const SECONDARY_RELATIVE_SAVE_DIRS: &[&str] = &[
    "system",
    "user",
    "local",
    "userdata",
    "user_data",
    "profiles",
    "profile",
];

/// Unity `*_Data/<dir>` 下允许按「强存档扩展名 + 严禁媒体/资源」探测的次级数据子目录（如 Easy Save 3 常见的 `game_data/*.es3`）
const UNITY_DATA_SECONDARY_DIRS: &[&str] = &[
    "game_data",
    "gamedata",
    "userdata",
    "user_data",
    "profiles",
    "profile",
];

/// Unity `*_Data/StreamingAssets/<dir>` 下允许按强存档特征探测的通用数据子目录（须严格无媒体/资源文件）
const STREAMING_ASSETS_SECONDARY_DIRS: &[&str] = &["xml", "json", "data", "userdata", "user_data"];

/// 明确属于游戏存档而非资源/日志的扩展名（用于根级文件与次级目录精准判定）
const UNAMBIGUOUS_SAVE_EXTS: &[&str] = &[
    "sav", "save", "savedata", "rpgsave", "rmmzsave", "es3", "nson", "sl2", "ksd", "kdt", "gsv",
    "rvdata2", "rvdata", "rxdata", "rsv", "sav2",
];

/// 指示目录更可能是引擎/二进制/资源包而非纯存档目录的扩展名
const POISON_BINARY_EXTS: &[&str] = &[
    "exe", "dll", "so", "dylib", "pak", "pck", "xp3", "unity3d", "assets", "ress", "resource",
    "bundle", "asar", "msi",
];

/// 静态媒体/引擎资产扩展名：用于阻止 `StreamingAssets/<data|xml|json>` 下的游戏资源目录被误判为存档目录
const MEDIA_OR_ASSET_EXTS: &[&str] = &[
    "png", "jpg", "jpeg", "webp", "bmp", "tga", "dds", "gif", "ogg", "wav", "mp3", "flac", "m4a",
    "bank", "mp4", "webm", "avi", "mov", "mkv", "ttf", "otf", "woff", "woff2", "ab", "hash", "fbx",
    "obj", "prefab", "mat", "shader", "lua", "cs",
];

const NOISE_EXTS: &[&str] = &["log", "tmp", "temp", "dmp", "mdmp", "lock", "lck", "etl"];

pub fn default_portable_excludes() -> Vec<String> {
    vec![
        "**/*.log".to_string(),
        "**/*.tmp".to_string(),
        "**/*.temp".to_string(),
        "**/*.dmp".to_string(),
        "**/*.bak".to_string(),
        "**/gamelog*.txt".to_string(),
        "**/player_log*.txt".to_string(),
        "**/output_log*.txt".to_string(),
        "**/log.txt".to_string(),
        "**/log_*.txt".to_string(),
        "**/*_log.txt".to_string(),
        "**/crash*.txt".to_string(),
        "**/steam_autocloud.vdf".to_string(),
        "**/Logs/**".to_string(),
        "**/Crashpad/**".to_string(),
        "**/Cache/**".to_string(),
        "**/ShaderCache/**".to_string(),
    ]
}

#[derive(Debug, Clone)]
pub struct PortableRelativeDiscovery {
    pub scopes: Vec<ScopeRule>,
    pub has_confirmed_save_files: bool,
    pub matched_templates: Vec<String>,
}

/// 扫描游戏安装目录 `<gameRoot>` 下真实存在的相对路径存档（不限于特定引擎）：
/// 1. `<gameRoot>/<GameSave|Save|Saves|SaveData|SteamData|UserData|...>`
/// 2. `<gameRoot>/*_Data/<SaveData|Save|Saves|GameSave|...>`（Unity `Application.dataPath` 相对存档）
/// 3. `<gameRoot>/www/save`、`<gameRoot>/game/saves`、`<gameRoot>/Saved/SaveGames`、`<gameRoot>/*/Saved/SaveGames`
/// 4. `<gameRoot>/system` 等次级目录（严格校验内部存在 `save*.dat` / `*.sav` 等真实存档且无二进制）
/// 5. `<gameRoot>` 根目录直放的强扩展名存档文件（如 Tyrano `tyranoproject_*.sav`），强制 `IncludeGlobs` 防止吞并整个游戏本体
pub fn discover_portable_relative_scopes(install_root: &Path) -> PortableRelativeDiscovery {
    let mut scopes = Vec::new();
    let mut matched_templates = Vec::new();
    let mut seen_roots = HashSet::<String>::new();
    let mut has_confirmed_save_files = false;
    let mut next_idx = 1usize;

    if !install_root.is_dir() {
        return PortableRelativeDiscovery {
            scopes,
            has_confirmed_save_files,
            matched_templates,
        };
    }

    let mut try_add_dir = |rel_slash: String, guard: CandidateGuard| {
        let tpl = format!("<gameRoot>/{rel_slash}");
        let key = tpl.to_ascii_lowercase();
        if seen_roots.contains(&key) {
            return;
        }
        let abs = install_root.join(rel_slash.replace('/', std::path::MAIN_SEPARATOR_STR));
        let Some(stats) = inspect_candidate_dir(&abs) else {
            return;
        };
        if stats.has_poison_binary || stats.non_noise_files == 0 {
            return;
        }
        if guard.forbid_media_assets && stats.has_media_or_asset {
            return;
        }
        if guard.require_strong_save && !stats.has_strong_save_file {
            return;
        }
        if guard.require_unambiguous_save_ext && !stats.has_unambiguous_save_ext {
            return;
        }
        if stats.has_strong_save_file {
            has_confirmed_save_files = true;
        }
        seen_roots.insert(key);
        matched_templates.push(tpl.clone());
        scopes.push(ScopeRule::File(FileScopeRule {
            id: format!("portable-rel-{next_idx}"),
            root: tpl,
            policy: FileScopePolicy::WholeSubtree,
            include: Vec::new(),
            exclude: default_portable_excludes(),
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
            max_file_count: DEFAULT_MAX_FILE_COUNT,
        }));
        next_idx += 1;
    };

    let Ok(entries) = fs::read_dir(install_root) else {
        return PortableRelativeDiscovery {
            scopes,
            has_confirmed_save_files,
            matched_templates,
        };
    };

    let mut top_dirs: Vec<String> = Vec::new();
    let mut root_save_exts: BTreeSet<String> = BTreeSet::new();

    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        if ft.is_dir() {
            top_dirs.push(name);
        } else if ft.is_file() {
            if let Some(ext) = entry.path().extension().and_then(|e| e.to_str()) {
                let ext_lower = ext.to_ascii_lowercase();
                if UNAMBIGUOUS_SAVE_EXTS.contains(&ext_lower.as_str()) {
                    root_save_exts.insert(ext_lower);
                }
            }
        }
    }
    top_dirs.sort_by_key(|a| a.to_ascii_lowercase());

    for dir_name in &top_dirs {
        let lower = dir_name.to_ascii_lowercase();

        // 1. 顶层高确定性相对存档目录
        if PRIMARY_RELATIVE_SAVE_DIRS.contains(&lower.as_str()) {
            try_add_dir(dir_name.clone(), CandidateGuard::PRIMARY);
            continue;
        }

        // 2. 顶层次级目录（如 Prison/system/save.dat），必须含强存档特征文件
        if SECONDARY_RELATIVE_SAVE_DIRS.contains(&lower.as_str()) {
            try_add_dir(dir_name.clone(), CandidateGuard::SECONDARY_STRONG);
            continue;
        }

        // 3. Unity `*_Data/<SaveDir|game_data>` 与 `*_Data/StreamingAssets/<SaveDir|XML>`
        if lower.ends_with("_data") {
            if let Ok(sub_entries) = fs::read_dir(install_root.join(dir_name)) {
                let mut subs: Vec<String> = sub_entries
                    .flatten()
                    .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect();
                subs.sort_by_key(|a| a.to_ascii_lowercase());
                for sub in subs {
                    let sub_lower = sub.to_ascii_lowercase();
                    if PRIMARY_RELATIVE_SAVE_DIRS.contains(&sub_lower.as_str()) {
                        try_add_dir(format!("{dir_name}/{sub}"), CandidateGuard::PRIMARY);
                    } else if UNITY_DATA_SECONDARY_DIRS.contains(&sub_lower.as_str()) {
                        try_add_dir(
                            format!("{dir_name}/{sub}"),
                            CandidateGuard::STRICT_UNAMBIGUOUS_EXT,
                        );
                    } else if sub_lower == "streamingassets" {
                        if let Ok(sa_entries) =
                            fs::read_dir(install_root.join(dir_name).join(&sub))
                        {
                            let mut sa_subs: Vec<String> = sa_entries
                                .flatten()
                                .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
                                .map(|e| e.file_name().to_string_lossy().into_owned())
                                .collect();
                            sa_subs.sort_by_key(|a| a.to_ascii_lowercase());
                            for sa_sub in sa_subs {
                                let sa_lower = sa_sub.to_ascii_lowercase();
                                if PRIMARY_RELATIVE_SAVE_DIRS.contains(&sa_lower.as_str()) {
                                    try_add_dir(
                                        format!("{dir_name}/{sub}/{sa_sub}"),
                                        CandidateGuard::PRIMARY,
                                    );
                                } else if STREAMING_ASSETS_SECONDARY_DIRS
                                    .contains(&sa_lower.as_str())
                                {
                                    try_add_dir(
                                        format!("{dir_name}/{sub}/{sa_sub}"),
                                        CandidateGuard::SECONDARY_NO_MEDIA,
                                    );
                                }
                            }
                        }
                    }
                }
            }
            continue;
        }

        // 4. 常见引擎嵌套相对存档路径
        if lower == "www" {
            try_add_dir(format!("{dir_name}/save"), CandidateGuard::PRIMARY);
            try_add_dir(format!("{dir_name}/saves"), CandidateGuard::PRIMARY);
        } else if lower == "game" {
            try_add_dir(format!("{dir_name}/saves"), CandidateGuard::PRIMARY);
            try_add_dir(format!("{dir_name}/save"), CandidateGuard::PRIMARY);
        } else if lower == "saved" {
            try_add_dir(format!("{dir_name}/SaveGames"), CandidateGuard::PRIMARY);
        } else if install_root.join(dir_name).join("Saved").join("SaveGames").is_dir() {
            // Unreal Engine 便携模式：<gameRoot>/<ProjectDir>/Saved/SaveGames
            try_add_dir(
                format!("{dir_name}/Saved/SaveGames"),
                CandidateGuard::PRIMARY,
            );
        }
    }

    // 5. 根目录直放的强扩展名存档文件（如 TyranoBuilder `<gameRoot>/tyranoproject_*.sav`）
    if !root_save_exts.is_empty() {
        has_confirmed_save_files = true;
        let includes: Vec<String> = root_save_exts.into_iter().map(|e| format!("*.{e}")).collect();
        matched_templates.push(format!("<gameRoot> ({})", includes.join(", ")));
        scopes.push(ScopeRule::File(FileScopeRule {
            id: format!("portable-root-saves-{next_idx}"),
            root: "<gameRoot>".to_string(),
            policy: FileScopePolicy::IncludeGlobs,
            include: includes,
            exclude: default_portable_excludes(),
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
            max_file_count: DEFAULT_MAX_FILE_COUNT,
        }));
    }

    PortableRelativeDiscovery {
        scopes,
        has_confirmed_save_files,
        matched_templates,
    }
}

/// 将新发现的 Scope 安全合并到现有规则中（按规范化 kind + root 去重，绝不覆盖已有范围）。
/// 返回实际新增的模板路径列表。
pub fn merge_unique_scopes(rule: &mut SaveRuleDocument, extra: Vec<ScopeRule>) -> Vec<String> {
    let mut existing_keys: HashSet<String> = rule.scopes.iter().map(scope_dedup_key).collect();
    let mut added = Vec::new();
    for scope in extra {
        let key = scope_dedup_key(&scope);
        if existing_keys.insert(key) {
            let label = match &scope {
                ScopeRule::File(f) => f.root.clone(),
                ScopeRule::Registry(r) => r.root.clone(),
            };
            added.push(label);
            rule.scopes.push(scope);
        }
    }
    added
}

fn scope_dedup_key(scope: &ScopeRule) -> String {
    match scope {
        ScopeRule::File(f) => {
            let norm_root = f
                .root
                .trim()
                .replace('\\', "/")
                .trim_end_matches('/')
                .to_ascii_lowercase();
            // `<gameRoot>` 下可能按不同通配符拆分为不同文件组，附加 include 列表区分
            if norm_root == "<gameroot>" {
                let mut inc = f.include.clone();
                inc.sort();
                format!("file:{norm_root}:{}", inc.join(",").to_ascii_lowercase())
            } else {
                format!("file:{norm_root}")
            }
        }
        ScopeRule::Registry(r) => {
            let norm = r
                .root
                .trim()
                .replace('/', "\\")
                .trim_end_matches('\\')
                .to_ascii_lowercase();
            format!("reg:{norm}")
        }
    }
}

#[derive(Clone, Copy)]
struct CandidateGuard {
    require_strong_save: bool,
    require_unambiguous_save_ext: bool,
    forbid_media_assets: bool,
}

impl CandidateGuard {
    const PRIMARY: Self = Self {
        require_strong_save: false,
        require_unambiguous_save_ext: false,
        forbid_media_assets: false,
    };
    const SECONDARY_STRONG: Self = Self {
        require_strong_save: true,
        require_unambiguous_save_ext: false,
        forbid_media_assets: false,
    };
    const SECONDARY_NO_MEDIA: Self = Self {
        require_strong_save: true,
        require_unambiguous_save_ext: false,
        forbid_media_assets: true,
    };
    const STRICT_UNAMBIGUOUS_EXT: Self = Self {
        require_strong_save: true,
        require_unambiguous_save_ext: true,
        forbid_media_assets: true,
    };
}

struct DirInspectStats {
    non_noise_files: usize,
    has_strong_save_file: bool,
    has_unambiguous_save_ext: bool,
    has_poison_binary: bool,
    has_media_or_asset: bool,
}

fn inspect_candidate_dir(dir: &Path) -> Option<DirInspectStats> {
    if !dir.is_dir() {
        return None;
    }
    let mut non_noise_files = 0usize;
    let mut has_strong_save_file = false;
    let mut has_unambiguous_save_ext = false;
    let mut has_poison_binary = false;
    let mut has_media_or_asset = false;
    let mut visited = 0usize;

    for entry in WalkDir::new(dir)
        .max_depth(3)
        .follow_links(false)
        .into_iter()
        .flatten()
    {
        if !entry.file_type().is_file() {
            continue;
        }
        visited += 1;
        if visited > MAX_DIR_INSPECT_FILES {
            return None;
        }
        let path = entry.path();
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();

        if POISON_BINARY_EXTS.contains(&ext.as_str()) {
            has_poison_binary = true;
            break;
        }
        if MEDIA_OR_ASSET_EXTS.contains(&ext.as_str()) {
            has_media_or_asset = true;
        }
        if NOISE_EXTS.contains(&ext.as_str()) {
            continue;
        }
        non_noise_files += 1;
        if UNAMBIGUOUS_SAVE_EXTS.contains(&ext.as_str()) {
            has_unambiguous_save_ext = true;
            has_strong_save_file = true;
        } else if (matches!(ext.as_str(), "dat" | "json" | "bin" | "s" | "data")
            && (stem.contains("save")
                || stem.contains("slot")
                || stem.contains("global")
                || stem.contains("system")
                || stem.contains("profile")
                || stem.contains("user")))
            || (ext == "xml"
                && (stem.contains("save") || stem.contains("slot") || stem.contains("profile")))
        {
            has_strong_save_file = true;
        }
    }

    Some(DirInspectStats {
        non_noise_files,
        has_strong_save_file,
        has_unambiguous_save_ext,
        has_poison_binary,
        has_media_or_asset,
    })
}
