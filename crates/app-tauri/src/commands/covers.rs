use crate::error::AppErrorPayload;
use crate::state::DesktopAppState;
use gamesaver_rule_engine::PathVar;
use gamesaver_save_vault::GameRecord;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use tauri::State;

const MAX_COVER_BYTES: usize = 8 * 1024 * 1024;
const COVER_EXTENSIONS: &[&str] = &["jpg", "jpeg", "png", "webp", "gif"];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CoverAssetView {
    pub data_url: String,
    /// custom | steam_cache | game_dir
    pub source: String,
}

fn safe_cover_stem(game_id: &str) -> String {
    game_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

pub(crate) fn covers_dir(state: &DesktopAppState) -> PathBuf {
    state.data_root.join("covers")
}

pub(crate) fn find_custom_cover_path(state: &DesktopAppState, game_id: &str) -> Option<PathBuf> {
    let dir = covers_dir(state);
    let stem = safe_cover_stem(game_id);
    for ext in COVER_EXTENSIONS {
        let p = dir.join(format!("{stem}.{ext}"));
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

fn remove_existing_custom_covers(state: &DesktopAppState, game_id: &str) {
    let dir = covers_dir(state);
    let stem = safe_cover_stem(game_id);
    for ext in COVER_EXTENSIONS {
        let p = dir.join(format!("{stem}.{ext}"));
        if p.is_file() {
            let _ = fs::remove_file(p);
        }
    }
}

fn detect_image_mime_and_ext(bytes: &[u8]) -> Option<(&'static str, &'static str)> {
    if bytes.len() >= 8 && bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some(("image/png", "png"));
    }
    if bytes.len() >= 3 && bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some(("image/jpeg", "jpg"));
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some(("image/webp", "webp"));
    }
    if bytes.len() >= 6 && (bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")) {
        return Some(("image/gif", "gif"));
    }
    None
}

fn to_data_url(bytes: &[u8]) -> Option<String> {
    let (mime, _) = detect_image_mime_and_ext(bytes)?;
    Some(format!("data:{mime};base64,{}", encode_base64(bytes)))
}

fn read_cover_bytes_from_file(path: &Path) -> Option<(&'static str, Vec<u8>)> {
    let meta = fs::metadata(path).ok()?;
    if meta.len() == 0 || meta.len() as usize > MAX_COVER_BYTES {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    let (_, ext) = detect_image_mime_and_ext(&bytes)?;
    Some((ext, bytes))
}

fn bytes_to_cover_view(bytes: &[u8], source: &str) -> Option<CoverAssetView> {
    let data_url = to_data_url(bytes)?;
    Some(CoverAssetView {
        data_url,
        source: source.to_string(),
    })
}

fn parse_hex_key_16(hex: &str) -> Option<[u8; 16]> {
    let clean = hex.trim();
    if clean.len() != 32 {
        return None;
    }
    let mut out = [0u8; 16];
    for (idx, chunk) in clean.as_bytes().chunks_exact(2).enumerate() {
        let s = std::str::from_utf8(chunk).ok()?;
        out[idx] = u8::from_str_radix(s, 16).ok()?;
    }
    Some(out)
}

fn decode_rpgm_encrypted_png(raw: &[u8], key: Option<&[u8; 16]>) -> Option<Vec<u8>> {
    if raw.len() < 32 || !raw.starts_with(b"RPGMV") {
        return None;
    }
    let mut out = raw[16..].to_vec();
    if let Some(k) = key {
        for (dst, kb) in out.iter_mut().take(16).zip(k.iter()) {
            *dst ^= *kb;
        }
        if detect_image_mime_and_ext(&out).is_some() {
            return Some(out);
        }
        // Key didn't match; restore payload for standard PNG+IHDR fallback check below.
        out[..16].copy_from_slice(&raw[16..32]);
    }
    const RPGMV_HEADER: &[u8; 16] = b"RPGMV\x00\x00\x00\x00\x03\x01\x00\x00\x00\x00\x00";
    const PNG_IHDR_16: &[u8; 16] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR";
    if &raw[..16] == RPGMV_HEADER && out.len() >= 24 {
        let w = u32::from_be_bytes([out[16], out[17], out[18], out[19]]);
        let h = u32::from_be_bytes([out[20], out[21], out[22], out[23]]);
        if (16..=8192).contains(&w) && (16..=8192).contains(&h) {
            out[..16].copy_from_slice(PNG_IHDR_16);
            return Some(out);
        }
    }
    None
}

fn read_rpgm_title_candidate(
    path: &Path,
    encryption_key: Option<&[u8; 16]>,
) -> Option<(&'static str, Vec<u8>)> {
    let meta = fs::metadata(path).ok()?;
    if meta.len() < 4096 || meta.len() as usize > MAX_COVER_BYTES {
        return None;
    }
    let lower = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if lower.ends_with(".png_") || lower.ends_with(".rpgmvp") {
        let raw = fs::read(path).ok()?;
        let png = decode_rpgm_encrypted_png(&raw, encryption_key)?;
        return Some(("png", png));
    }
    if COVER_EXTENSIONS
        .iter()
        .any(|ext| lower.ends_with(&format!(".{ext}")))
    {
        return read_cover_bytes_from_file(path);
    }
    None
}

fn load_rpgm_title_cover_bytes(root: &Path) -> Option<(&'static str, Vec<u8>)> {
    for (sys_rel, titles_rel) in [
        ("data/System.json", "img/titles1"),
        ("www/data/System.json", "www/img/titles1"),
    ] {
        let titles_dir = root.join(titles_rel);
        if !titles_dir.is_dir() {
            continue;
        }
        let (title1_name, enc_key) = fs::read_to_string(root.join(sys_rel))
            .ok()
            .and_then(|txt| {
                serde_json::from_str::<serde_json::Value>(txt.trim_start_matches('\u{feff}')).ok()
            })
            .map(|v| {
                let t1 = v
                    .get("title1Name")
                    .and_then(|x| x.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);
                let key = v
                    .get("encryptionKey")
                    .and_then(|x| x.as_str())
                    .and_then(parse_hex_key_16);
                (t1, key)
            })
            .unwrap_or((None, None));

        // 优先匹配 System.json 声明的 title1Name（既精准又是首屏标题图，避免误抓 TrueEnd 剧透图）
        if let Some(stem) = title1_name {
            for ext in ["png", "jpg", "jpeg", "webp", "png_", "rpgmvp"] {
                let candidate = titles_dir.join(format!("{stem}.{ext}"));
                if candidate.is_file() {
                    if let Some(decoded) = read_rpgm_title_candidate(&candidate, enc_key.as_ref()) {
                        return Some(decoded);
                    }
                }
            }
        }

        // 回退：扫描 titles1 下最大有效图像（含加密 `.png_` / `.rpgmvp`）
        let Ok(entries) = fs::read_dir(&titles_dir) else {
            continue;
        };
        let mut candidates: Vec<(u64, PathBuf)> = entries
            .flatten()
            .filter_map(|e| {
                let p = e.path();
                if !p.is_file() {
                    return None;
                }
                let size = e.metadata().map(|m| m.len()).unwrap_or(0);
                if size >= 4096 && (size as usize) <= MAX_COVER_BYTES {
                    Some((size, p))
                } else {
                    None
                }
            })
            .collect();
        candidates.sort_by_key(|b| std::cmp::Reverse(b.0));
        for (_, p) in candidates {
            if let Some(decoded) = read_rpgm_title_candidate(&p, enc_key.as_ref()) {
                return Some(decoded);
            }
        }
    }
    None
}

fn collect_candidate_steam_roots(state: &DesktopAppState, game: &GameRecord) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    // 1. 从游戏目录向上回溯寻找 steamapps 的父目录（支持主盘库）
    let mut cur = game.install_root.as_path();
    while let Some(parent) = cur.parent() {
        if cur
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case("steamapps"))
        {
            roots.push(parent.to_path_buf());
            break;
        }
        cur = parent;
    }
    // 2. 从 PathResolver 的 SteamUserData 回溯（<Steam主安装目录>/userdata -> 兼容副盘 SteamLibrary 游戏！）
    if let Some(userdata) = state.resolver.context().known_roots.get(&PathVar::SteamUserData) {
        if let Some(parent) = userdata.parent() {
            let p = parent.to_path_buf();
            if !roots
                .iter()
                .any(|r| r.to_string_lossy().eq_ignore_ascii_case(&p.to_string_lossy()))
            {
                roots.push(p);
            }
        }
    }
    roots
}

/// 从本机 Steam `appcache/librarycache` 零延迟定位高质量横版封面（兼容主盘与副盘 SteamLibrary）
fn find_steam_cached_cover(state: &DesktopAppState, game: &GameRecord) -> Option<PathBuf> {
    if game.platform_source != "steam" {
        return None;
    }
    let app_id = game.platform_app_id.as_deref()?.trim();
    if app_id.is_empty() {
        return None;
    }
    let steam_roots = collect_candidate_steam_roots(state, game);
    let mut candidates: Vec<(i32, u64, PathBuf)> = Vec::new();
    for steam_root in steam_roots {
        let cache_root = steam_root.join("appcache").join("librarycache");
        if !cache_root.is_dir() {
            continue;
        }
        let app_dir = cache_root.join(app_id);
        if app_dir.is_dir() {
            collect_steam_cache_images(&app_dir, 0, &mut candidates);
        }
        // 兼容旧版 Steam 平铺缓存 `<appid>_header.jpg` / `<appid>_library_hero.jpg`
        for (score, suffix) in [
            (100, format!("{app_id}_header.jpg")),
            (90, format!("{app_id}_library_hero.jpg")),
            (80, format!("{app_id}_library_600x900.jpg")),
        ] {
            let p = cache_root.join(suffix);
            if let Ok(meta) = fs::metadata(&p) {
                if meta.is_file() && meta.len() > 2048 {
                    candidates.push((score, meta.len(), p));
                }
            }
        }
    }

    candidates.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)));
    candidates.into_iter().next().map(|(_, _, p)| p)
}

fn collect_steam_cache_images(dir: &Path, depth: usize, out: &mut Vec<(i32, u64, PathBuf)>) {
    if depth > 2 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_steam_cache_images(&path, depth + 1, out);
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let lower = name.to_ascii_lowercase();
        let is_img = COVER_EXTENSIONS
            .iter()
            .any(|ext| lower.ends_with(&format!(".{ext}")));
        if !is_img || lower.contains("blur") || lower.contains("logo") || lower.contains("icon") {
            continue;
        }
        let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
        if size < 2048 || size as usize > MAX_COVER_BYTES {
            continue;
        }
        let mut score = 40;
        if lower.contains("library_header") || lower.starts_with("header") {
            score = 120;
        } else if lower.contains("library_hero") {
            score = 95;
        } else if lower.contains("library_capsule") || lower.contains("library_600x900") {
            score = 80;
        }
        if lower.contains("schinese") || lower.contains("tchinese") {
            score += 5;
        }
        out.push((score, size, path));
    }
}

/// 扫描本地/冷门游戏目录自带封面或标题画面（含根目录显式封面、Ren'Py `main_menu`、RPG Maker MV/MZ 明文及加密标题图）
fn load_game_dir_cover_bytes(game: &GameRecord) -> Option<(&'static str, Vec<u8>)> {
    let root = &game.install_root;
    if !root.is_dir() {
        return None;
    }

    // 1. 根目录显式封面文件
    for stem in ["cover", "header", "banner", "poster", "thumbnail", "title"] {
        for ext in COVER_EXTENSIONS {
            let p = root.join(format!("{stem}.{ext}"));
            if p.is_file() {
                if let Some(res) = read_cover_bytes_from_file(&p) {
                    return Some(res);
                }
            }
        }
    }

    // 2. Ren'Py 主菜单封面
    for rel in [
        "game/gui/main_menu.png",
        "game/gui/main_menu.jpg",
        "game/gui/main_menu.webp",
    ] {
        let p = root.join(rel);
        if p.is_file() {
            if let Some(res) = read_cover_bytes_from_file(&p) {
                return Some(res);
            }
        }
    }

    // 3. RPG Maker MV / MZ 标题画面（支持 System.json title1Name 优先匹配与 `.png_` / `.rpgmvp` 标准解码）
    load_rpgm_title_cover_bytes(root)
}

/// 按 `custom` → `steam_cache` → `game_dir` 优先级解析游戏封面原始字节 `(ext, bytes, source)`。
pub(crate) fn resolve_cover_bytes(
    state: &DesktopAppState,
    game: &GameRecord,
) -> Option<(&'static str, Vec<u8>, &'static str)> {
    if let Some(custom_path) = find_custom_cover_path(state, &game.game_id) {
        if let Some((ext, bytes)) = read_cover_bytes_from_file(&custom_path) {
            return Some((ext, bytes, "custom"));
        }
    }
    if let Some(steam_path) = find_steam_cached_cover(state, game) {
        if let Some((ext, bytes)) = read_cover_bytes_from_file(&steam_path) {
            return Some((ext, bytes, "steam_cache"));
        }
    }
    if let Some((ext, bytes)) = load_game_dir_cover_bytes(game) {
        return Some((ext, bytes, "game_dir"));
    }
    None
}

pub fn get_cover_inner(
    state: &DesktopAppState,
    game_id: &str,
) -> Result<Option<CoverAssetView>, AppErrorPayload> {
    if let Some(custom_path) = find_custom_cover_path(state, game_id) {
        if let Some((_, bytes)) = read_cover_bytes_from_file(&custom_path) {
            if let Some(view) = bytes_to_cover_view(&bytes, "custom") {
                return Ok(Some(view));
            }
        }
    }
    let game = state.vault.get_game(game_id)?;
    if let Some((_, bytes, source)) = resolve_cover_bytes(state, &game) {
        if let Some(view) = bytes_to_cover_view(&bytes, source) {
            return Ok(Some(view));
        }
    }
    Ok(None)
}

pub(crate) fn write_cover_bytes_unchecked(
    state: &DesktopAppState,
    game_id: &str,
    bytes: &[u8],
) -> Result<CoverAssetView, AppErrorPayload> {
    if bytes.is_empty() || bytes.len() > MAX_COVER_BYTES {
        return Err(AppErrorPayload::validation(
            "封面图片为空或超过 8 MB 体积上限",
        ));
    }
    let Some((mime, ext)) = detect_image_mime_and_ext(bytes) else {
        return Err(AppErrorPayload::validation(
            "仅支持 PNG / JPG / WebP / GIF 格式图片",
        ));
    };
    let dir = covers_dir(state);
    fs::create_dir_all(&dir).map_err(|e| AppErrorPayload::internal(e.to_string()))?;
    remove_existing_custom_covers(state, game_id);

    let dest = dir.join(format!("{}.{ext}", safe_cover_stem(game_id)));
    fs::write(&dest, bytes).map_err(|e| AppErrorPayload::internal(e.to_string()))?;

    Ok(CoverAssetView {
        data_url: format!("data:{mime};base64,{}", encode_base64(bytes)),
        source: "custom".to_string(),
    })
}

pub fn save_cover_bytes_inner(
    state: &DesktopAppState,
    game_id: &str,
    bytes: &[u8],
) -> Result<CoverAssetView, AppErrorPayload> {
    let _ = state.vault.get_game(game_id)?;
    write_cover_bytes_unchecked(state, game_id, bytes)
}

pub fn set_cover_file_inner(
    state: &DesktopAppState,
    game_id: &str,
    file_path: &str,
) -> Result<CoverAssetView, AppErrorPayload> {
    let path = PathBuf::from(file_path.trim());
    if !path.is_file() {
        return Err(AppErrorPayload::validation(format!(
            "封面文件不存在：{}",
            path.display()
        )));
    }
    let bytes = fs::read(&path).map_err(|e| AppErrorPayload::validation(format!("读取封面失败：{e}")))?;
    save_cover_bytes_inner(state, game_id, &bytes)
}

#[tauri::command]
pub fn library_get_cover(
    state: State<'_, DesktopAppState>,
    game_id: String,
) -> Result<Option<CoverAssetView>, AppErrorPayload> {
    get_cover_inner(&state, &game_id)
}

#[tauri::command]
pub fn library_set_cover_file(
    state: State<'_, DesktopAppState>,
    game_id: String,
    file_path: String,
) -> Result<CoverAssetView, AppErrorPayload> {
    set_cover_file_inner(&state, &game_id, &file_path)
}

#[tauri::command]
pub async fn library_set_cover_url(
    state: State<'_, DesktopAppState>,
    game_id: String,
    image_url: String,
) -> Result<CoverAssetView, AppErrorPayload> {
    let trimmed = image_url.trim();
    if !(trimmed.starts_with("https://") || trimmed.starts_with("http://")) {
        return Err(AppErrorPayload::validation(
            "请输入有效的 http:// 或 https:// 图片地址",
        ));
    }
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(20))
        .build()
        .map_err(|e| AppErrorPayload::internal(e.to_string()))?;
    let resp = client
        .get(trimmed)
        .send()
        .await
        .map_err(|e| AppErrorPayload::validation(format!("下载封面失败：{e}")))?;
    if !resp.status().is_success() {
        return Err(AppErrorPayload::validation(format!(
            "封面地址返回状态码 {}",
            resp.status()
        )));
    }
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| AppErrorPayload::validation(format!("读取封面响应失败：{e}")))?;
    save_cover_bytes_inner(&state, &game_id, &bytes)
}

#[tauri::command]
pub fn library_clear_cover(
    state: State<'_, DesktopAppState>,
    game_id: String,
) -> Result<Option<CoverAssetView>, AppErrorPayload> {
    let _ = state.vault.get_game(&game_id)?;
    remove_existing_custom_covers(&state, &game_id);
    get_cover_inner(&state, &game_id)
}

pub(crate) fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}
