use regex::Regex;
use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

/// 静态守卫 1：前端 `ui/src/api/commands.ts` 调用的每个 Tauri Command 必须 100% 在 Rust `generate_handler!` 注册
#[test]
fn frontend_commands_match_registered_tauri_handlers() {
    let root = repo_root();
    let rust_lib = fs::read_to_string(root.join("crates/app-tauri/src/lib.rs")).unwrap();
    let ts_cmds = fs::read_to_string(root.join("ui/src/api/commands.ts")).unwrap();

    let rust_re = Regex::new(r"commands::([a-z0-9_]+)").unwrap();
    let registered: BTreeSet<String> = rust_re
        .captures_iter(&rust_lib)
        .map(|c| c[1].to_string())
        .collect();
    assert!(!registered.is_empty());

    let ts_re = Regex::new(r#"invoke(?:<[^>]+>)?\(\s*"([a-z0-9_]+)""#).unwrap();
    let invoked: BTreeSet<String> = ts_re
        .captures_iter(&ts_cmds)
        .map(|c| c[1].to_string())
        .collect();
    assert!(!invoked.is_empty());

    let missing_in_rust: Vec<_> = invoked.difference(&registered).collect();
    assert!(
        missing_in_rust.is_empty(),
        "前端调用了未在 Rust 注册的命令：{missing_in_rust:?}"
    );
}

/// 静态守卫 2：前端 `ui/src/api/events.ts` 订阅的每个事件名必须 100% 匹配 Rust `events.rs` 常量
#[test]
fn frontend_events_match_backend_event_constants() {
    let root = repo_root();
    let rust_events = fs::read_to_string(root.join("crates/app-tauri/src/events.rs")).unwrap();
    let ts_events = fs::read_to_string(root.join("ui/src/api/events.ts")).unwrap();

    let ev_re = Regex::new(r#""([a-z]+://[a-z0-9\-]+)""#).unwrap();
    let backend_set: BTreeSet<String> = ev_re
        .captures_iter(&rust_events)
        .map(|c| c[1].to_string())
        .collect();
    let frontend_set: BTreeSet<String> = ev_re
        .captures_iter(&ts_events)
        .map(|c| c[1].to_string())
        .collect();

    assert_eq!(
        frontend_set, backend_set,
        "前后端事件名集合必须 100% 双向对齐"
    );
}
