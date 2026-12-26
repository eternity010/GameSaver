use std::path::Path;

pub(super) const NOISE_DIR_SEGMENTS: &[&str] = &[
    "shadercache",
    "shader_cache",
    "vulkan",
    "gpucache",
    "code cache",
    "dawncache",
    "graphite_dawn_cache",
    "grshadercache",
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
    "blob storage",
    "service worker",
    "il2cpp",
    // Chromium / NW.js / Electron 浏览器外壳运行时内部目录（绝非游戏存档）
    "data_reduction_proxy_leveldb",
    "shared_proto_db",
    "web applications",
    "extension state",
    "extensions",
    "platform notifications",
    "site characteristics database",
    "sync data",
    "sync extension settings",
    "feature engagement tracker",
    "autofillstrikedatabase",
    "segmentation platform",
    "budgetdatabase",
    "gcm store",
    "optimization_guide_hint_cache_store",
    "optimization_guide_model_metadata",
    "optimization_guide_prediction_model_downloads",
    "safe browsing",
    "video_decode_stats",
    "videodecodestats",
    "session storage",
    "pepper data",
    "browsermetrics",
    "component_crx_cache",
    "hyphen-data",
    "widevinecdm",
    "pkimetadata",
    "origintrials",
    "trust protection lists",
    "certificaterevocation",
    "meipreload",
    "shared dictionary",
];

pub(super) const NOISE_EXTENSIONS: &[&str] = &[
    "log",
    "xlog",
    "old",
    "dmp",
    "mdmp",
    "tmp",
    "lock",
    "lck",
    "pid",
    "pak",
    "dll",
    "exe",
    "ico",
    "pma",
    "crdownload",
    "mp4",
    "bik",
    "webm",
    "mkv",
    "avi",
    "wav",
    "ogg",
    "mp3",
    "pdb",
    "etl",
];

pub(super) const NOISE_EXACT_FILENAMES: &[&str] = &[
    // LevelDB / Chromium 浏览器内部状态文件（NW.js / Electron 游戏启停必写，绝非业务存档）
    "log",
    "log.old",
    "lock",
    "current",
    "local state",
    "preferences",
    "secure preferences",
    "history",
    "history provider cache",
    "history-journal",
    "web data",
    "web data-journal",
    "quotamanager",
    "quotamanager-journal",
    "cookies",
    "cookies-journal",
    "favicons",
    "favicons-journal",
    "top sites",
    "visited links",
    "login data",
    "shortcuts",
    "network persistent state",
    "networkdatamigrated",
    "transportsecurity",
    "reporting and nel",
    "reporting and nel-journal",
    "trust tokens",
    "trust tokens-journal",
    "current session",
    "current tabs",
    "last session",
    "last tabs",
    "chrome_shutdown_ms.txt",
    "first run",
    "last version",
    "last browser",
    "module info cache",
    "module info cache-journal",
    "first party sets",
    "first party sets-journal",
    "media history",
    "media history-journal",
    "heavy ad intervention",
    "heavy ad intervention-journal",
    "safebrowsing cookies",
    "safebrowsing cookies-journal",
    "network action predictor",
    "network action predictor-journal",
    "dips",
    "dips-journal",
    "dips-wal",
    "dips-shm",
    "sharedstorage",
    "sharedstorage-wal",
    "sharedstorage-shm",
];

/// 第三方输入法 / 显卡驱动 / 系统组件注入游戏进程产生的噪声路径片段
const INJECTED_VENDOR_PATH_SUBSTRS: &[&str] = &[
    "/tencent/wetype/",
    "/sogoupy/",
    "/sogouinput/",
    "/baiduinput/",
    "/nvidia/",
    "/nvidia corporation/",
    "/amd/",
    "/intel/",
    "/microsoft/windows/",
    "/microsoft/clr_",
    "/microsoft/cryptneturlcache/",
    "/microsoft/edge/",
    "/microsoft/internet explorer/",
];

/// 按词元边界匹配的 `.txt` 日志文件名特征（避免误杀 `dialog.txt`/`prologue.txt`/`catalog.txt`）
const TXT_NOISE_TOKENS: &[&str] = &[
    "log",
    "logs",
    "gamelog",
    "playerlog",
    "outputlog",
    "debug",
    "error",
    "crash",
    "trace",
    "output",
    "console",
    "stdout",
    "stderr",
    "telemetry",
];

pub(super) fn first_noise_dir_segment(tpl_lower: &str) -> Option<&'static str> {
    let dir_part = tpl_lower.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
    for seg in dir_part.split('/') {
        for noise in NOISE_DIR_SEGMENTS {
            if seg == *noise {
                return Some(noise);
            }
        }
        if seg.starts_with("old_gpucache_") {
            return Some("old_gpucache_*");
        }
        if seg.starts_with("chrome-extension_") {
            return Some("chrome-extension_*");
        }
    }
    None
}

pub(super) fn is_injected_vendor_or_system_path(tpl_lower: &str) -> bool {
    if tpl_lower.contains(":/windows/") || tpl_lower.starts_with("<winprogramdata>/microsoft/") {
        return true;
    }
    INJECTED_VENDOR_PATH_SUBSTRS
        .iter()
        .any(|pat| tpl_lower.contains(pat))
}

pub(super) fn is_noise_filename(file_name_lower: &str, stem_lower: &str, ext_lower: &str, tpl_lower: &str) -> bool {
    if NOISE_EXTENSIONS.contains(&ext_lower) || NOISE_EXACT_FILENAMES.contains(&file_name_lower) {
        return true;
    }
    if file_name_lower.starts_with("old_gpucache_") {
        return true;
    }
    if ext_lower == "txt" && is_noise_txt_stem(stem_lower) {
        return true;
    }
    // Chromium `User Data` 内非 Local Storage / file__0 的 LevelDB `MANIFEST-*` 属于浏览器外壳索引
    if file_name_lower.starts_with("manifest-")
        && tpl_lower.contains("/user data/")
        && !tpl_lower.contains("/local storage/")
        && !tpl_lower.contains("/file__0.")
    {
        return true;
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

pub(super) fn extract_file_parts(path: &Path) -> (String, String, String) {
    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    (file_name, stem, ext)
}
