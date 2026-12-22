use gamesaver_session_runtime::SessionExitDiagnostics;
use serde::Serialize;
use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_LOG_LINES: usize = 120;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionDiagnosticLogRow<'a> {
    ts: i64,
    session_id: &'a str,
    game_id: &'a str,
    exit_snapshot_id: Option<&'a str>,
    #[serde(flatten)]
    diagnostics: &'a SessionExitDiagnostics,
}

/// 将单次游戏会话退出时的轻量诊断摘要追加写入 `<data_root>/logs/session-diagnostics.jsonl`
/// （严格滚动截断最近 120 条，磁盘占用恒定 < 64 KB，用于复盘 L3 学习与进程树追踪结果）。
pub fn append_session_diagnostic(
    data_root: &Path,
    session_id: &str,
    game_id: &str,
    exit_snapshot_id: Option<&str>,
    diagnostics: &SessionExitDiagnostics,
) {
    let logs_dir = data_root.join("logs");
    if fs::create_dir_all(&logs_dir).is_err() {
        return;
    }
    let path = logs_dir.join("session-diagnostics.jsonl");
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let row = SessionDiagnosticLogRow {
        ts,
        session_id,
        game_id,
        exit_snapshot_id,
        diagnostics,
    };
    let Ok(line) = serde_json::to_string(&row) else {
        return;
    };

    let mut lines: Vec<String> = fs::read_to_string(&path)
        .ok()
        .map(|raw| {
            raw.lines()
                .filter(|l| !l.trim().is_empty())
                .map(|l| l.to_string())
                .collect()
        })
        .unwrap_or_default();
    lines.push(line);
    if lines.len() > MAX_LOG_LINES {
        let drop_n = lines.len() - MAX_LOG_LINES;
        lines.drain(..drop_n);
    }
    let mut payload = lines.join("\n");
    payload.push('\n');
    let _ = fs::write(&path, payload);
}

#[cfg(test)]
mod tests {
    use super::*;
    use gamesaver_ipc_proto::SessionCaptureMode;

    #[test]
    fn append_session_diagnostic_writes_valid_jsonl_and_rolls_at_cap() {
        let tmp = tempfile::TempDir::new().unwrap();
        let diag = SessionExitDiagnostics {
            mode: SessionCaptureMode::FullLearning,
            duration_ms: 120_000,
            tracked_pid_count: 3,
            raw_file_events: 2,
            raw_registry_events: 0,
            suggested_scopes: 1,
            filtered_noise_count: 9,
            top_candidates: vec![],
        };
        for i in 0..(MAX_LOG_LINES + 15) {
            append_session_diagnostic(
                tmp.path(),
                &format!("sess-{i}"),
                "dokidoki-massage",
                None,
                &diag,
            );
        }
        let raw = fs::read_to_string(tmp.path().join("logs/session-diagnostics.jsonl")).unwrap();
        let lines: Vec<&str> = raw.lines().collect();
        assert_eq!(lines.len(), MAX_LOG_LINES);
        let first: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
        let last: serde_json::Value = serde_json::from_str(lines[MAX_LOG_LINES - 1]).unwrap();
        assert_eq!(first["sessionId"], "sess-15");
        assert_eq!(last["sessionId"], format!("sess-{}", MAX_LOG_LINES + 14));
        assert_eq!(last["trackedPidCount"], 3);
    }
}
