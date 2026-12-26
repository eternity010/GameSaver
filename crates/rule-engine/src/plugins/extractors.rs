use super::ExtractorSpec;
use crate::discovery::extract_pe_version_info;
use globset::Glob;
use regex::Regex;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

const MAX_EXTRACTOR_FILE_BYTES: u64 = 16 * 1024 * 1024;

fn find_first_matching_file(
    install_root: &Path,
    rel_files: &[String],
    source_glob: &str,
) -> Option<PathBuf> {
    let matcher = Glob::new(&source_glob.to_ascii_lowercase())
        .ok()?
        .compile_matcher();
    rel_files
        .iter()
        .find(|f| matcher.is_match(f.to_ascii_lowercase()))
        .map(|rel| install_root.join(rel))
}

fn read_bounded_bytes(path: &Path) -> Option<Vec<u8>> {
    let meta = fs::metadata(path).ok()?;
    if meta.len() > MAX_EXTRACTOR_FILE_BYTES {
        return None;
    }
    fs::read(path).ok()
}

pub(super) fn run_extractors(
    extractors: &[ExtractorSpec],
    install_root: &Path,
    exe_abs: &Path,
    rel_files: &[String],
) -> HashMap<String, String> {
    let mut vars = HashMap::new();
    for ext in extractors {
        match ext {
            ExtractorSpec::DirName { output } => {
                if let Some(name) = install_root.file_name().and_then(|s| s.to_str()) {
                    let clean = sanitize_extracted_segment(name);
                    if !clean.is_empty() {
                        vars.entry(output.clone()).or_insert(clean);
                    }
                }
            }
            ExtractorSpec::TextTrim { source_glob, output } => {
                if let Some(path) = find_first_matching_file(install_root, rel_files, source_glob) {
                    if let Some(bytes) = read_bounded_bytes(&path) {
                        if let Ok(text) = String::from_utf8(bytes) {
                            let val = text
                                .lines()
                                .map(str::trim)
                                .find(|l| !l.is_empty() && !l.starts_with('#'))
                                .map(sanitize_extracted_relpath)
                                .unwrap_or_default();
                            if !val.is_empty() {
                                vars.entry(output.clone()).or_insert(val);
                            }
                        }
                    }
                }
            }
            ExtractorSpec::IniKey {
                source_glob,
                section,
                key,
                output,
            } => {
                if let Some(path) = find_first_matching_file(install_root, rel_files, source_glob) {
                    if let Some(bytes) = read_bounded_bytes(&path) {
                        let text = String::from_utf8_lossy(&bytes);
                        if let Some(val) = parse_ini_key(&text, section.as_deref(), key) {
                            let clean = sanitize_extracted_segment(&val);
                            if !clean.is_empty() {
                                vars.entry(output.clone()).or_insert(clean);
                            }
                        }
                    }
                }
            }
            ExtractorSpec::JsonPointer {
                source_glob,
                pointer,
                output,
            } => {
                if let Some(path) = find_first_matching_file(install_root, rel_files, source_glob) {
                    if let Some(bytes) = read_bounded_bytes(&path) {
                        if let Ok(val) = serde_json::from_slice::<serde_json::Value>(&bytes) {
                            if let Some(s) = val.pointer(pointer).and_then(|v| v.as_str()) {
                                let clean = sanitize_extracted_segment(s);
                                if !clean.is_empty() {
                                    vars.entry(output.clone()).or_insert(clean);
                                }
                            }
                        }
                    }
                }
            }
            ExtractorSpec::RegexFile {
                source_glob,
                pattern,
                group,
                output,
            } => {
                if let Some(path) = find_first_matching_file(install_root, rel_files, source_glob) {
                    if let (Some(bytes), Ok(re)) = (read_bounded_bytes(&path), Regex::new(pattern)) {
                        let text = String::from_utf8_lossy(&bytes);
                        if let Some(caps) = re.captures(&text) {
                            if let Some(m) = caps.get(*group) {
                                let clean = sanitize_extracted_relpath(m.as_str());
                                if !clean.is_empty() {
                                    vars.entry(output.clone()).or_insert(clean);
                                }
                            }
                        }
                    }
                }
            }
            ExtractorSpec::UnityGlobalGameManagers {
                source_glob,
                company_var,
                product_var,
            } => {
                if let Some(path) = find_first_matching_file(install_root, rel_files, source_glob) {
                    if let Some(bytes) = read_bounded_bytes(&path) {
                        if let Some((company, product)) = parse_unity_company_product(&bytes) {
                            vars.entry(company_var.clone()).or_insert(company);
                            vars.entry(product_var.clone()).or_insert(product);
                        }
                    }
                }
                // 若二进制未提取到，尝试 PE VersionInfo 兜底
                if !vars.contains_key(company_var) || !vars.contains_key(product_var) {
                    if let Some(pe) = extract_pe_version_info(exe_abs) {
                        if let Some(c) = pe
                            .company_name
                            .map(|s| sanitize_extracted_segment(&s))
                            .filter(|s| !s.is_empty())
                        {
                            vars.entry(company_var.clone()).or_insert(c);
                        }
                        if let Some(p) = pe
                            .product_name
                            .map(|s| sanitize_extracted_segment(&s))
                            .filter(|s| !s.is_empty())
                        {
                            vars.entry(product_var.clone()).or_insert(p);
                        }
                    }
                }
            }
            ExtractorSpec::GodotProjectConfig {
                source_glob,
                name_var,
                custom_dir_var,
            } => {
                if let Some(path) = find_first_matching_file(install_root, rel_files, source_glob) {
                    if let Some(bytes) = read_bounded_bytes(&path) {
                        let text = String::from_utf8_lossy(&bytes);
                        if let Some(name) = parse_ini_key(&text, Some("application"), "config/name")
                        {
                            let clean = sanitize_extracted_segment(&name);
                            if !clean.is_empty() {
                                vars.entry(name_var.clone()).or_insert(clean);
                            }
                        }
                        let use_custom = parse_ini_key(
                            &text,
                            Some("application"),
                            "config/use_custom_user_dir",
                        )
                        .map(|v| v.eq_ignore_ascii_case("true"))
                        .unwrap_or(false);
                        if use_custom {
                            if let Some(custom) = parse_ini_key(
                                &text,
                                Some("application"),
                                "config/custom_user_dir_name",
                            ) {
                                let clean = sanitize_extracted_relpath(&custom);
                                if !clean.is_empty() {
                                    vars.entry(custom_dir_var.clone()).or_insert(clean);
                                }
                            }
                        }
                    }
                }
            }
            ExtractorSpec::PeVersionInfo {
                company_var,
                product_var,
            } => {
                if let Some(pe) = extract_pe_version_info(exe_abs) {
                    if let (Some(var), Some(val)) = (company_var, pe.company_name) {
                        let clean = sanitize_extracted_segment(&val);
                        if !clean.is_empty() {
                            vars.entry(var.clone()).or_insert(clean);
                        }
                    }
                    if let (Some(var), Some(val)) = (product_var, pe.product_name) {
                        let clean = sanitize_extracted_segment(&val);
                        if !clean.is_empty() {
                            vars.entry(var.clone()).or_insert(clean);
                        }
                    }
                }
            }
        }
    }
    vars
}

pub(super) fn substitute_vars(template: &str, vars: &HashMap<String, String>) -> Option<String> {
    let mut result = template.to_string();
    for (k, v) in vars {
        let placeholder = format!("${{{k}}}");
        if result.contains(&placeholder) {
            result = result.replace(&placeholder, v);
        }
    }
    if result.contains("${") {
        None
    } else {
        Some(result)
    }
}

fn parse_ini_key(content: &str, target_section: Option<&str>, target_key: &str) -> Option<String> {
    let mut current_section = String::new();
    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            current_section = line[1..line.len() - 1].trim().to_string();
            continue;
        }
        if let Some(sec) = target_section {
            if !current_section.eq_ignore_ascii_case(sec) {
                continue;
            }
        }
        if let Some((k, v)) = line.split_once('=') {
            if k.trim().eq_ignore_ascii_case(target_key) {
                let cleaned = v.trim().trim_matches('"').trim_matches('\'').to_string();
                if !cleaned.is_empty() {
                    return Some(cleaned);
                }
            }
        }
    }
    None
}

/// 从 Unity `globalgamemanagers` PlayerSettings 序列化流中提取 `(companyName, productName)`。
/// 实测覆盖 Unity 2019 / 2021 / 2022 / 2023 / Unity 6 (6000.x)：
/// 1. 优先匹配文本调试格式与测试哨兵 `PlayerSettings\0`；
/// 2. 锚定 `PlayerSettings` 内部固定出现的 `public.app-category.` 字符串，向前 768B 窗口内提取首个合法对齐 `(company, product)` 字符串对；
/// 3. 兼容不含 `public.app-category.` 的早期 Unity，在前 16 KiB 内定位首个合法非版本号对齐字符串对。
pub fn parse_unity_company_product(bytes: &[u8]) -> Option<(String, String)> {
    if let Ok(as_text) = std::str::from_utf8(bytes) {
        if let (Some(c), Some(p)) = (
            parse_ini_key(as_text, None, "companyName"),
            parse_ini_key(as_text, None, "productName"),
        ) {
            return Some((sanitize_extracted_segment(&c), sanitize_extracted_segment(&p)));
        }
    }

    const MARKER: &[u8] = b"PlayerSettings\0";
    if let Some(pos) = find_subslice(bytes, MARKER) {
        if let Some(pair) = read_two_aligned_strings(&bytes[pos + MARKER.len()..]) {
            return Some(pair);
        }
    }

    const APP_CAT_ANCHOR: &[u8] = b"public.app-category.";
    if let Some(anchor_pos) = find_subslice(bytes, APP_CAT_ANCHOR) {
        let win_start = (anchor_pos.saturating_sub(768) + 3) & !3;
        let win_end = anchor_pos.saturating_sub(16);
        if let Some(pair) = scan_aligned_ident_pair(bytes, win_start, win_end) {
            return Some(pair);
        }
    }

    let early_end = bytes.len().saturating_sub(16).min(16_384);
    scan_aligned_ident_pair(bytes, 0, early_end)
}

fn scan_aligned_ident_pair(bytes: &[u8], start: usize, end: usize) -> Option<(String, String)> {
    let mut offset = (start + 3) & !3;
    while offset < end {
        if let Some((s1, next1)) = read_aligned_string(bytes, offset) {
            if looks_like_unity_ident(&s1) {
                if let Some((s2, _)) = read_aligned_string(bytes, next1) {
                    if looks_like_unity_ident(&s2) {
                        return Some((
                            sanitize_extracted_segment(&s1),
                            sanitize_extracted_segment(&s2),
                        ));
                    }
                }
            }
        }
        offset += 4;
    }
    None
}

fn read_two_aligned_strings(slice: &[u8]) -> Option<(String, String)> {
    let (s1, next1) = read_aligned_string(slice, 0)?;
    let (s2, _) = read_aligned_string(slice, next1)?;
    if looks_like_unity_ident(&s1) && looks_like_unity_ident(&s2) {
        Some((
            sanitize_extracted_segment(&s1),
            sanitize_extracted_segment(&s2),
        ))
    } else {
        None
    }
}

fn read_aligned_string(bytes: &[u8], offset: usize) -> Option<(String, usize)> {
    if offset + 4 > bytes.len() {
        return None;
    }
    let len = u32::from_le_bytes(bytes[offset..offset + 4].try_into().ok()?) as usize;
    if len == 0 || len > 96 || offset + 4 + len > bytes.len() {
        return None;
    }
    let text = std::str::from_utf8(&bytes[offset + 4..offset + 4 + len]).ok()?;
    let padded = (len + 3) & !3;
    let next = offset + 4 + padded;
    if next > bytes.len() {
        return None;
    }
    if bytes[offset + 4 + len..next].iter().any(|b| *b != 0) {
        return None;
    }
    Some((text.to_string(), next))
}

fn looks_like_unity_ident(s: &str) -> bool {
    let trimmed = s.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return false;
    }
    if trimmed
        .chars()
        .any(|c| c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
    {
        return false;
    }
    if !trimmed.chars().any(|c| c.is_alphabetic()) {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "very low"
            | "low"
            | "medium"
            | "high"
            | "very high"
            | "ultra"
            | "fantastic"
            | "beautiful"
            | "good"
            | "simple"
            | "fast"
            | "fastest"
            | "horizontal"
            | "vertical"
            | "left"
            | "right"
            | "up"
            | "down"
            | "submit"
            | "cancel"
            | "fire1"
            | "fire2"
            | "fire3"
            | "jump"
            | "mouse x"
            | "mouse y"
            | "mouse scrollwheel"
    ) || lower.starts_with("public.app-category.")
    {
        return false;
    }
    if lower.starts_with('v')
        && lower.len() <= 8
        && lower[1..].chars().all(|c| c.is_ascii_digit() || c == '.')
        && lower[1..].chars().any(|c| c.is_ascii_digit())
    {
        return false;
    }
    true
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn sanitize_extracted_segment(raw: &str) -> String {
    raw.trim()
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
        .collect::<String>()
        .trim()
        .to_string()
}

fn sanitize_extracted_relpath(raw: &str) -> String {
    raw.trim()
        .replace('\\', "/")
        .split('/')
        .map(sanitize_extracted_segment)
        .filter(|s| !s.is_empty() && s != "." && s != "..")
        .collect::<Vec<_>>()
        .join("/")
}
