//! 前后端 IPC 与事件契约集成测试。
//!
//! 校验三件事：
//! 1. `src/api.ts` 调用的每个命令都在 `src-tauri/src/lib.rs` 的 `generate_handler![]` 中注册，且无孤立注册；
//! 2. `src/api.ts` 传递的参数对象键名（camelCase）与对应 `#[tauri::command]` 的 Rust 参数名完全一致，且不缺必填参数；
//! 3. 前端 `listen(...)` 监听的事件名与后端 `emit` / `broadcast` 发布的事件名双向对齐。

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("src-tauri parent is repo root")
        .to_path_buf()
}

fn snake_to_camel(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut upper_next = false;
    for ch in input.chars() {
        if ch == '_' {
            upper_next = true;
        } else if upper_next {
            out.push(ch.to_ascii_uppercase());
            upper_next = false;
        } else {
            out.push(ch);
        }
    }
    out
}

fn strip_comments(source: &str, single_and_template_strings: bool) -> String {
    let chars: Vec<char> = source.chars().collect();
    let mut out = String::with_capacity(source.len());
    let mut i = 0;
    let mut in_string: Option<char> = None;
    while i < chars.len() {
        let ch = chars[i];
        let next = chars.get(i + 1).copied().unwrap_or('\0');
        if let Some(quote) = in_string {
            out.push(ch);
            if ch == '\\' && i + 1 < chars.len() {
                out.push(next);
                i += 2;
                continue;
            }
            if ch == quote {
                in_string = None;
            }
            i += 1;
            continue;
        }
        if ch == '/' && next == '/' {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if ch == '/' && next == '*' {
            i += 2;
            while i < chars.len() && !(chars[i] == '*' && chars.get(i + 1) == Some(&'/')) {
                if chars[i] == '\n' {
                    out.push('\n');
                }
                i += 1;
            }
            i += 2;
            continue;
        }
        if ch == '"' || (single_and_template_strings && (ch == '\'' || ch == '`')) {
            in_string = Some(ch);
        }
        out.push(ch);
        i += 1;
    }
    out
}

fn extract_registered_commands(lib_rs: &str) -> BTreeSet<String> {
    let cleaned = strip_comments(lib_rs, false);
    let marker = "tauri::generate_handler![";
    let start = cleaned
        .find(marker)
        .expect("lib.rs must contain tauri::generate_handler![")
        + marker.len();
    let rest = &cleaned[start..];
    let end = rest
        .find(']')
        .expect("generate_handler![] must have closing bracket");
    let block = &rest[..end];
    block
        .split(',')
        .filter_map(|item| {
            let trimmed = item.trim();
            if trimmed.is_empty() {
                None
            } else {
                trimmed.rsplit("::").next().map(|name| name.trim().to_string())
            }
        })
        .collect()
}

#[derive(Debug)]
struct RustCommandParam {
    wire_name: String,
    optional: bool,
}

fn split_top_level_commas(input: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut angle = 0i32;
    let mut paren = 0i32;
    let mut brace = 0i32;
    let mut bracket = 0i32;
    let mut in_string: Option<char> = None;
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if let Some(quote) = in_string {
            current.push(ch);
            if ch == '\\' && i + 1 < chars.len() {
                current.push(chars[i + 1]);
                i += 2;
                continue;
            }
            if ch == quote {
                in_string = None;
            }
            i += 1;
            continue;
        }
        match ch {
            '"' | '\'' | '`' => {
                in_string = Some(ch);
                current.push(ch);
            }
            '<' => {
                angle += 1;
                current.push(ch);
            }
            '>' => {
                angle -= 1;
                current.push(ch);
            }
            '(' => {
                paren += 1;
                current.push(ch);
            }
            ')' => {
                paren -= 1;
                current.push(ch);
            }
            '{' => {
                brace += 1;
                current.push(ch);
            }
            '}' => {
                brace -= 1;
                current.push(ch);
            }
            '[' => {
                bracket += 1;
                current.push(ch);
            }
            ']' => {
                bracket -= 1;
                current.push(ch);
            }
            ',' if angle == 0 && paren == 0 && brace == 0 && bracket == 0 => {
                let trimmed = current.trim().to_string();
                if !trimmed.is_empty() {
                    parts.push(trimmed);
                }
                current.clear();
            }
            _ => current.push(ch),
        }
        i += 1;
    }
    let trimmed = current.trim().to_string();
    if !trimmed.is_empty() {
        parts.push(trimmed);
    }
    parts
}

fn parse_backend_command_signatures(commands_dir: &Path) -> BTreeMap<String, Vec<RustCommandParam>> {
    let mut result = BTreeMap::new();
    for entry in fs::read_dir(commands_dir).expect("read src/commands") {
        let path = entry.expect("dir entry").path();
        if path.extension().and_then(|e| e.to_str()) != Some("rs")
            || path.file_name().and_then(|n| n.to_str()) == Some("mod.rs")
        {
            continue;
        }
        let raw = fs::read_to_string(&path).expect("read command file");
        let cleaned = strip_comments(&raw, false);
        let mut search_from = 0;
        while let Some(attr_rel) = cleaned[search_from..].find("#[tauri::command") {
            let attr_pos = search_from + attr_rel;
            let after_attr = &cleaned[attr_pos..];
            let fn_rel = match (after_attr.find("pub fn "), after_attr.find("pub async fn ")) {
                (Some(a), Some(b)) => a.min(b),
                (Some(a), None) => a,
                (None, Some(b)) => b,
                (None, None) => break,
            };
            let fn_start = attr_pos + fn_rel;
            let fn_slice = &cleaned[fn_start..];
            let Some(open_paren) = fn_slice.find('(') else {
                search_from = fn_start + 6;
                continue;
            };
            let header = &fn_slice[..open_paren];
            let name = header
                .split("fn ")
                .nth(1)
                .unwrap_or("")
                .trim()
                .to_string();

            // Match closing ')' for the parameter list
            let mut depth = 0i32;
            let mut close_paren = None;
            for (offset, ch) in fn_slice[open_paren..].char_indices() {
                match ch {
                    '(' => depth += 1,
                    ')' => {
                        depth -= 1;
                        if depth == 0 {
                            close_paren = Some(open_paren + offset);
                            break;
                        }
                    }
                    _ => {}
                }
            }
            let Some(close_paren) = close_paren else {
                search_from = fn_start + open_paren + 1;
                continue;
            };
            let params_str = &fn_slice[open_paren + 1..close_paren];
            let mut params = Vec::new();
            for raw_param in split_top_level_commas(params_str) {
                let Some((left, right)) = raw_param.split_once(':') else {
                    continue;
                };
                let param_name = left.trim().trim_start_matches("mut ").trim();
                let param_type = right.trim();
                let is_tauri_injected = param_type.contains("AppHandle")
                    || param_type.starts_with("State<")
                    || param_type.contains("::State<")
                    || param_type.contains("Window")
                    || param_type.contains("WebviewWindow");
                if is_tauri_injected {
                    continue;
                }
                let optional = param_type.starts_with("Option<")
                    || param_type.contains("::Option<");
                params.push(RustCommandParam {
                    wire_name: snake_to_camel(param_name),
                    optional,
                });
            }
            result.insert(name, params);
            search_from = fn_start + close_paren + 1;
        }
    }
    result
}

#[derive(Debug)]
struct FrontendInvokeCall {
    command: String,
    arg_keys: Option<BTreeSet<String>>,
}

fn extract_ts_object_keys(object_literal: &str) -> BTreeSet<String> {
    let trimmed = object_literal.trim();
    let inner = trimmed
        .strip_prefix('{')
        .and_then(|s| s.strip_suffix('}'))
        .unwrap_or("");
    let mut keys = BTreeSet::new();
    for part in split_top_level_commas(inner) {
        let part = part.trim();
        if part.is_empty() || part.starts_with("...") {
            continue;
        }
        let key = if let Some((left, _)) = part.split_once(':') {
            left.trim().trim_matches(['"', '\''])
        } else {
            part
        };
        if !key.is_empty() {
            keys.insert(key.to_string());
        }
    }
    keys
}

fn extract_ts_inline_type_keys(api_ts: &str, call_pos: usize, ident: &str) -> Option<BTreeSet<String>> {
    // Look backward within the enclosing function signature for `ident: { ... }`
    let prefix = &api_ts[..call_pos];
    let fn_start = prefix.rfind("export function ")?;
    let sig_slice = &prefix[fn_start..];
    let needle = format!("{ident}:");
    let type_start = sig_slice.find(&needle)? + needle.len();
    let after = sig_slice[type_start..].trim_start();
    if !after.starts_with('{') {
        return None;
    }
    let mut depth = 0i32;
    let mut end = None;
    for (offset, ch) in after.char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    end = Some(offset + 1);
                    break;
                }
            }
            _ => {}
        }
    }
    let block = &after[1..end? - 1];
    let mut keys = BTreeSet::new();
    for line in block.split([';', '\n']) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some((left, _)) = trimmed.split_once(':') {
            let key = left.trim().trim_end_matches('?').trim();
            if !key.is_empty() {
                keys.insert(key.to_string());
            }
        }
    }
    Some(keys)
}

fn extract_frontend_invokes(api_ts: &str) -> Vec<FrontendInvokeCall> {
    let cleaned = strip_comments(api_ts, true);
    let mut calls = Vec::new();
    let bytes = cleaned.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let rest = &cleaned[i..];
        let matched_len = if rest.starts_with("invokeCommand") {
            Some("invokeCommand".len())
        } else if rest.starts_with("invoke") {
            let prev_is_ident = i > 0
                && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
            let next_char = rest.as_bytes().get("invoke".len()).copied();
            if !prev_is_ident && matches!(next_char, Some(b'(' | b'<')) {
                Some("invoke".len())
            } else {
                None
            }
        } else {
            None
        };
        let Some(name_len) = matched_len else {
            i += rest.chars().next().map_or(1, char::len_utf8);
            continue;
        };

        // Skip function declaration `function invokeCommand<T>(...)`
        if i >= "function ".len() && &cleaned[i - "function ".len()..i] == "function " {
            i += name_len;
            continue;
        }

        let after_name = &cleaned[i + name_len..];
        // Skip optional generic `<...>`
        let mut cursor = 0usize;
        if after_name.starts_with('<') {
            let mut angle = 0i32;
            for (offset, ch) in after_name.char_indices() {
                match ch {
                    '<' => angle += 1,
                    '>' => {
                        angle -= 1;
                        if angle == 0 {
                            cursor = offset + 1;
                            break;
                        }
                    }
                    _ => {}
                }
            }
        }
        let after_generic = &after_name[cursor..];
        if !after_generic.starts_with('(') {
            i += name_len;
            continue;
        }
        let mut paren = 0i32;
        let mut close = None;
        let mut in_string: Option<char> = None;
        let chars: Vec<(usize, char)> = after_generic.char_indices().collect();
        let mut k = 0;
        while k < chars.len() {
            let (offset, ch) = chars[k];
            if let Some(quote) = in_string {
                if ch == '\\' && k + 1 < chars.len() {
                    k += 2;
                    continue;
                }
                if ch == quote {
                    in_string = None;
                }
                k += 1;
                continue;
            }
            match ch {
                '"' | '\'' | '`' => in_string = Some(ch),
                '(' => paren += 1,
                ')' => {
                    paren -= 1;
                    if paren == 0 {
                        close = Some(offset);
                        break;
                    }
                }
                _ => {}
            }
            k += 1;
        }
        let Some(close) = close else {
            i += name_len;
            continue;
        };
        let args_raw = &after_generic[1..close];
        let args = split_top_level_commas(args_raw);
        if let Some(first) = args.first() {
            let first = first.trim();
            if first.starts_with('"') && first.ends_with('"') && first.len() >= 2 {
                let command = first[1..first.len() - 1].to_string();
                let arg_keys = match args.get(1).map(|s| s.trim()) {
                    None => Some(BTreeSet::new()),
                    Some(second) if second.starts_with('{') && second.ends_with('}') => {
                        Some(extract_ts_object_keys(second))
                    }
                    Some(ident)
                        if ident
                            .chars()
                            .all(|c| c.is_ascii_alphanumeric() || c == '_') =>
                    {
                        extract_ts_inline_type_keys(&cleaned, i, ident)
                    }
                    Some(_) => None,
                };
                calls.push(FrontendInvokeCall { command, arg_keys });
            }
        }
        i += name_len + cursor + close + 1;
    }
    calls
}

fn collect_files(dir: &Path, extensions: &[&str], out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            // Skip frontend test helper directory when scanning production listeners
            if path.file_name().and_then(|n| n.to_str()) == Some("test") {
                continue;
            }
            collect_files(&path, extensions, out);
            continue;
        }
        let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if file_name.ends_with(".test.ts") {
            continue;
        }
        if path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| extensions.contains(&ext))
        {
            out.push(path);
        }
    }
}

fn extract_string_literals_after(source: &str, marker: &str) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    let mut search_from = 0;
    while let Some(rel) = source[search_from..].find(marker) {
        let pos = search_from + rel + marker.len();
        let rest = source[pos..].trim_start();
        if let Some(after_quote) = rest.strip_prefix('"') {
            if let Some(end_quote) = after_quote.find('"') {
                let literal = &after_quote[..end_quote];
                if !literal.is_empty() {
                    found.insert(literal.to_string());
                }
            }
        }
        search_from = pos;
    }
    found
}

fn extract_frontend_events(src_dir: &Path) -> BTreeSet<String> {
    let mut files = Vec::new();
    collect_files(src_dir, &["ts", "vue"], &mut files);
    let mut events = BTreeSet::new();
    for file in files {
        let raw = fs::read_to_string(&file).expect("read frontend source");
        let cleaned = strip_comments(&raw, true);
        let mut consts = BTreeMap::new();
        for line in cleaned.lines() {
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix("const ") {
                if let Some((left, right)) = rest.split_once('=') {
                    let name = left.trim();
                    let val = right.trim().trim_end_matches(';').trim();
                    if val.starts_with('"') && val.ends_with('"') && val.len() >= 2 {
                        consts.insert(name.to_string(), val[1..val.len() - 1].to_string());
                    }
                }
            }
        }
        let mut search_from = 0;
        while let Some(rel) = cleaned[search_from..].find("listen") {
            let idx = search_from + rel;
            let prev_ident = idx > 0
                && cleaned.as_bytes()[idx - 1].is_ascii_alphanumeric();
            if prev_ident {
                search_from = idx + 6;
                continue;
            }
            let after = &cleaned[idx + 6..];
            let mut cursor = 0usize;
            if after.starts_with('<') {
                let mut depth = 0i32;
                for (offset, ch) in after.char_indices() {
                    match ch {
                        '<' => depth += 1,
                        '>' => {
                            depth -= 1;
                            if depth == 0 {
                                cursor = offset + 1;
                                break;
                            }
                        }
                        _ => {}
                    }
                }
            }
            let after_generic = &after[cursor..];
            if let Some(after_paren) = after_generic.strip_prefix('(') {
                let arg = after_paren.split(',').next().unwrap_or("").trim();
                if arg.starts_with('"') && arg.ends_with('"') && arg.len() >= 2 {
                    events.insert(arg[1..arg.len() - 1].to_string());
                } else if let Some(resolved) = consts.get(arg) {
                    events.insert(resolved.clone());
                }
            }
            search_from = idx + 6;
        }
    }
    events
}

fn extract_backend_events(rust_src_dir: &Path) -> BTreeSet<String> {
    let mut files = Vec::new();
    collect_files(rust_src_dir, &["rs"], &mut files);
    let mut events = BTreeSet::new();

    // 1. Constants declared in events.rs (TASK_CHANGED, RUNTIME_CHANGED, LIBRARY_CHANGED)
    let events_rs = fs::read_to_string(rust_src_dir.join("events.rs")).expect("read events.rs");
    for line in strip_comments(&events_rs, false).lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("pub const ") && trimmed.contains(": &str = \"") {
            if let Some(start) = trimmed.find('"') {
                let rest = &trimmed[start + 1..];
                if let Some(end) = rest.find('"') {
                    events.insert(rest[..end].to_string());
                }
            }
        }
    }

    // 2. Direct string literal `.emit("...")` and `.broadcast("...")` across backend
    for file in files {
        let raw = fs::read_to_string(&file).expect("read rust source");
        let cleaned = strip_comments(&raw, false);
        // Ignore inline `mod tests { ... }` at the bottom of source files
        let prod_code = cleaned.split("mod tests {").next().unwrap_or(&cleaned);
        events.extend(extract_string_literals_after(prod_code, ".emit("));
        events.extend(extract_string_literals_after(prod_code, ".broadcast("));
    }

    events
}

#[test]
fn frontend_invocations_match_registered_tauri_commands() {
    let root = repo_root();
    let lib_rs = fs::read_to_string(root.join("src-tauri/src/lib.rs")).expect("read lib.rs");
    let api_ts = fs::read_to_string(root.join("src/api.ts")).expect("read src/api.ts");

    let registered = extract_registered_commands(&lib_rs);
    let frontend_calls = extract_frontend_invokes(&api_ts);
    let invoked: BTreeSet<String> = frontend_calls.iter().map(|c| c.command.clone()).collect();

    assert!(
        registered.len() >= 40,
        "sanity check failed: only parsed {} registered commands",
        registered.len()
    );

    let missing_in_backend: Vec<&String> = invoked.difference(&registered).collect();
    assert!(
        missing_in_backend.is_empty(),
        "前端 src/api.ts 调用了未在 lib.rs generate_handler![] 注册的命令：{missing_in_backend:#?}"
    );

    let unused_in_frontend: Vec<&String> = registered.difference(&invoked).collect();
    assert!(
        unused_in_frontend.is_empty(),
        "后端 lib.rs 注册了但前端 src/api.ts 未调用的孤立命令：{unused_in_frontend:#?}"
    );
}

#[test]
fn frontend_invoke_arg_keys_match_backend_command_parameters() {
    let root = repo_root();
    let api_ts = fs::read_to_string(root.join("src/api.ts")).expect("read src/api.ts");
    let backend_sigs = parse_backend_command_signatures(&root.join("src-tauri/src/commands"));
    let frontend_calls = extract_frontend_invokes(&api_ts);

    assert!(
        backend_sigs.len() >= 40,
        "sanity check failed: only parsed {} #[tauri::command] signatures",
        backend_sigs.len()
    );

    let mut mismatches = Vec::new();
    for call in &frontend_calls {
        let Some(params) = backend_sigs.get(&call.command) else {
            mismatches.push(format!("{}：未在 src-tauri/src/commands 中找到 #[tauri::command] 定义", call.command));
            continue;
        };
        let Some(sent_keys) = &call.arg_keys else {
            mismatches.push(format!("{}：无法解析前端传参对象结构，请显式传递对象字面量或内联类型", call.command));
            continue;
        };
        let expected_all: BTreeSet<String> = params.iter().map(|p| p.wire_name.clone()).collect();
        let expected_required: BTreeSet<String> = params
            .iter()
            .filter(|p| !p.optional)
            .map(|p| p.wire_name.clone())
            .collect();

        for key in sent_keys {
            if !expected_all.contains(key) {
                mismatches.push(format!(
                    "{}：前端传递了后端不存在的参数 `{key}`（后端允许：{expected_all:?}）",
                    call.command
                ));
            }
        }
        for req in &expected_required {
            if !sent_keys.contains(req) {
                mismatches.push(format!(
                    "{}：前端缺少后端必填参数 `{req}`（前端传递：{sent_keys:?}）",
                    call.command
                ));
            }
        }
    }

    assert!(
        mismatches.is_empty(),
        "前后端 IPC 参数契约不一致：\n{}",
        mismatches.join("\n")
    );
}

#[test]
fn frontend_and_backend_event_names_match() {
    let root = repo_root();
    let frontend_events = extract_frontend_events(&root.join("src"));
    let backend_events = extract_backend_events(&root.join("src-tauri/src"));

    assert!(
        !frontend_events.is_empty() && !backend_events.is_empty(),
        "event extraction sanity check failed: frontend={frontend_events:?} backend={backend_events:?}"
    );

    let missing_on_backend: Vec<&String> = frontend_events.difference(&backend_events).collect();
    assert!(
        missing_on_backend.is_empty(),
        "前端 listen 监听了后端未发布的事件：{missing_on_backend:#?}"
    );

    let unused_on_frontend: Vec<&String> = backend_events.difference(&frontend_events).collect();
    assert!(
        unused_on_frontend.is_empty(),
        "后端发布了但前端未监听的事件：{unused_on_frontend:#?}"
    );
}
