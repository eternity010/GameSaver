use serde::Serialize;
use tauri::{AppHandle, Emitter};

pub const EVENT_DAEMON_STATUS_CHANGED: &str = "daemon://status-changed";
pub const EVENT_SESSION_STARTED: &str = "session://started";
pub const EVENT_SESSION_HOT_SNAPSHOT: &str = "session://hot-snapshot";
pub const EVENT_SESSION_EXITED: &str = "session://exited";
pub const EVENT_RULE_SUGGESTION_READY: &str = "rule://suggestion-ready";
pub const EVENT_VAULT_WORKSPACE_CHANGED: &str = "vault://workspace-changed";
pub const EVENT_SYNC_TRANSFER_PROGRESS: &str = "sync://transfer-progress";
pub const EVENT_SYNC_CONFLICT_DETECTED: &str = "sync://conflict-detected";
pub const EVENT_SYNC_COMPLETED: &str = "sync://completed";
pub const EVENT_COVER_CAPTURE_READY: &str = "cover://capture-ready";
pub const EVENT_COVER_CAPTURE_FAILED: &str = "cover://capture-failed";
pub const EVENT_COVER_UPDATED: &str = "cover://updated";
pub const EVENT_BODY_UPDATE_PROGRESS: &str = "library://body-update-progress";

pub const ALL_EVENTS: &[&str] = &[
    EVENT_DAEMON_STATUS_CHANGED,
    EVENT_SESSION_STARTED,
    EVENT_SESSION_HOT_SNAPSHOT,
    EVENT_SESSION_EXITED,
    EVENT_RULE_SUGGESTION_READY,
    EVENT_VAULT_WORKSPACE_CHANGED,
    EVENT_SYNC_TRANSFER_PROGRESS,
    EVENT_SYNC_CONFLICT_DETECTED,
    EVENT_SYNC_COMPLETED,
    EVENT_COVER_CAPTURE_READY,
    EVENT_COVER_CAPTURE_FAILED,
    EVENT_COVER_UPDATED,
    EVENT_BODY_UPDATE_PROGRESS,
];

pub fn emit_event<T: Serialize + Clone>(app: &AppHandle, event_name: &str, payload: T) {
    let _ = app.emit(event_name, payload);
}
