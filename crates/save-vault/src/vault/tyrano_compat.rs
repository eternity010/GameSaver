use std::path::Path;

const TYRANO_HEADER_SCAN_LIMIT: usize = 1024;
const TYRANO_HASH_LEN: usize = 16;

/// 判断目标路径是否为 TyranoScript Ver5 主存档文件（`<projectID>_tyrano_data.sav`）。
pub(super) fn is_tyrano_data_sav(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .map(|name| name.to_ascii_lowercase().ends_with("_tyrano_data.sav"))
        .unwrap_or(false)
}

/// 在 TyranoScript Ver5 存档头部定位 16 位 `hash` 令牌的字节区间。
///
/// TyranoScript Ver5 (`kag.js`) 会在 Electron `Local Storage` 中按 `<安装目录>_<projectID>`
/// 写入随机 16 位防篡改校验键 `save_key_val`，并在 `<projectID>_tyrano_data.sav` 头部保存：
/// - 默认 URL 编码格式：`%7B%22kind%22%3A%22save%22%2C%22hash%22%3A%22<16位字母数字>%22...`
/// - 或明文 JSON 格式：`{"kind":"save","hash":"<16位字母数字>"...`
pub(super) fn find_tyrano_hash_span(bytes: &[u8]) -> Option<(usize, usize)> {
    let head_len = bytes.len().min(TYRANO_HEADER_SCAN_LIMIT);
    let head = std::str::from_utf8(&bytes[..head_len]).ok()?;
    let head_lower = head.to_ascii_lowercase();

    // 1. URL 编码格式（Electron + configSave: "file" / "webstorage" 默认格式）
    if head_lower.contains("%22kind%22%3a%22save%22") {
        let marker = "%22hash%22%3a%22";
        if let Some(pos) = head_lower.find(marker) {
            let start = pos + marker.len();
            let end = start + TYRANO_HASH_LEN;
            if end + 3 <= bytes.len()
                && bytes[start..end].iter().all(|b| b.is_ascii_alphanumeric())
                && bytes[end..end + 3].eq_ignore_ascii_case(b"%22")
            {
                return Some((start, end));
            }
        }
    }

    // 2. 明文 JSON 兜底格式
    if head.contains("\"kind\":\"save\"") {
        let marker = "\"hash\":\"";
        if let Some(pos) = head.find(marker) {
            let start = pos + marker.len();
            let end = start + TYRANO_HASH_LEN;
            if end < bytes.len()
                && bytes[start..end].iter().all(|b| b.is_ascii_alphanumeric())
                && bytes[end] == b'"'
            {
                return Some((start, end));
            }
        }
    }

    None
}

/// 恢复快照时对齐 TyranoScript Ver5 本地 `hash` 校验键：
/// 当目标磁盘已存在本目录/本机的合法 `*_tyrano_data.sav`（其 `hash` 与当前机器 Electron
/// `Local Storage` 绑定）而待恢复快照来自迁移前旧目录或其他电脑时，仅替换头部 16 字节 `hash`
/// 令牌，完全保留待恢复快照的全部存档槽位与进度数据，防止启动时触发 `save_file_violation` 拦截。
pub(super) fn reconcile_tyrano_save_bytes(
    dest: &Path,
    existing_bytes: &[u8],
    staged_bytes: &[u8],
) -> Option<Vec<u8>> {
    if !is_tyrano_data_sav(dest) {
        return None;
    }
    let (ex_start, ex_end) = find_tyrano_hash_span(existing_bytes)?;
    let (st_start, st_end) = find_tyrano_hash_span(staged_bytes)?;
    let existing_hash = &existing_bytes[ex_start..ex_end];
    let staged_hash = &staged_bytes[st_start..st_end];
    if existing_hash == staged_hash {
        return None;
    }
    let mut patched = staged_bytes.to_vec();
    patched[st_start..st_end].copy_from_slice(existing_hash);
    Some(patched)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconciles_url_encoded_tyrano_hash_without_touching_save_payload() {
        let existing = b"%7B%22kind%22%3A%22save%22%2C%22hash%22%3A%22bj6ZI5SDeUNi29x5%22%2C%22data%22%3A%5B%7B%22title%22%3A%22new%22%7D%5D%7D";
        let staged = b"%7B%22kind%22%3A%22save%22%2C%22hash%22%3A%22ABo7Mh4hmDjLZsXm%22%2C%22data%22%3A%5B%7B%22title%22%3A%22old_slot%22%7D%5D%7D";
        let dest = Path::new("E:/GAMEsaver2games/lovelymoment-414d2c10/tyranoproject_tyrano_data.sav");

        let patched = reconcile_tyrano_save_bytes(dest, existing, staged)
            .expect("different Tyrano hash must be reconciled");
        assert_eq!(
            String::from_utf8(patched).unwrap(),
            "%7B%22kind%22%3A%22save%22%2C%22hash%22%3A%22bj6ZI5SDeUNi29x5%22%2C%22data%22%3A%5B%7B%22title%22%3A%22old_slot%22%7D%5D%7D"
        );
    }

    #[test]
    fn skips_reconcile_when_hash_matches_or_not_tyrano_data_sav() {
        let same = b"%7B%22kind%22%3A%22save%22%2C%22hash%22%3A%22bj6ZI5SDeUNi29x5%22%2C%22data%22%3A%5B%5D%7D";
        let dest = Path::new("tyranoproject_tyrano_data.sav");
        assert!(reconcile_tyrano_save_bytes(dest, same, same).is_none());

        let other = Path::new("tyranoproject_sf.sav");
        let staged = b"%7B%22kind%22%3A%22save%22%2C%22hash%22%3A%22ABo7Mh4hmDjLZsXm%22%7D";
        assert!(reconcile_tyrano_save_bytes(other, same, staged).is_none());
    }

    #[test]
    fn reconciles_plain_json_tyrano_hash_as_fallback() {
        let existing = br#"{"kind":"save","hash":"bj6ZI5SDeUNi29x5","data":[{"slot":2}]}"#;
        let staged = br#"{"kind":"save","hash":"ABo7Mh4hmDjLZsXm","data":[{"slot":1}]}"#;
        let dest = Path::new("mygame_tyrano_data.sav");

        let patched = reconcile_tyrano_save_bytes(dest, existing, staged)
            .expect("plain JSON Tyrano hash must be reconciled");
        assert_eq!(
            String::from_utf8(patched).unwrap(),
            r#"{"kind":"save","hash":"bj6ZI5SDeUNi29x5","data":[{"slot":1}]}"#
        );
    }
}
