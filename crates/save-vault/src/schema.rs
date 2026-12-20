use crate::error::VaultError;
use rusqlite::Connection;
use std::time::{SystemTime, UNIX_EPOCH};

pub const CURRENT_SCHEMA_VERSION: i64 = 1;

const MIGRATION_V1_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS schema_migrations (
    version          INTEGER PRIMARY KEY,
    applied_at       INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS games (
    game_id           TEXT PRIMARY KEY,
    display_name      TEXT NOT NULL,
    install_root      TEXT NOT NULL,
    executable_rel    TEXT NOT NULL,
    platform_source   TEXT NOT NULL,
    platform_app_id   TEXT,
    steam_id_override TEXT,
    active_branch     TEXT NOT NULL DEFAULT 'main',
    head_snapshot_id  TEXT,
    body_module_json  TEXT,
    created_at        INTEGER NOT NULL,
    updated_at        INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS save_rules (
    rule_id           TEXT PRIMARY KEY,
    game_id           TEXT NOT NULL REFERENCES games(game_id) ON DELETE CASCADE,
    status            TEXT NOT NULL,
    source            TEXT NOT NULL,
    confidence        INTEGER NOT NULL,
    rule_yaml         TEXT NOT NULL,
    created_at        INTEGER NOT NULL,
    updated_at        INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_save_rules_game_status ON save_rules(game_id, status);

CREATE TABLE IF NOT EXISTS snapshots (
    snapshot_id       TEXT PRIMARY KEY,
    game_id           TEXT NOT NULL REFERENCES games(game_id) ON DELETE CASCADE,
    parent_id         TEXT REFERENCES snapshots(snapshot_id) ON DELETE SET NULL,
    second_parent_id  TEXT REFERENCES snapshots(snapshot_id) ON DELETE SET NULL,
    branch_name       TEXT NOT NULL,
    kind              TEXT NOT NULL,
    device_id         TEXT NOT NULL,
    note              TEXT,
    file_count        INTEGER NOT NULL,
    registry_count    INTEGER NOT NULL,
    logical_bytes     INTEGER NOT NULL,
    stored_bytes      INTEGER NOT NULL,
    manifest_blob     BLOB NOT NULL,
    pinned            INTEGER NOT NULL DEFAULT 0,
    created_at        INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_snapshots_game_branch ON snapshots(game_id, branch_name, created_at DESC);

CREATE TABLE IF NOT EXISTS branches (
    game_id           TEXT NOT NULL REFERENCES games(game_id) ON DELETE CASCADE,
    branch_name       TEXT NOT NULL,
    tip_snapshot_id   TEXT NOT NULL REFERENCES snapshots(snapshot_id),
    is_conflict       INTEGER NOT NULL DEFAULT 0,
    updated_at        INTEGER NOT NULL,
    PRIMARY KEY (game_id, branch_name)
);

CREATE TABLE IF NOT EXISTS cas_objects (
    object_hash       TEXT PRIMARY KEY,
    kind              TEXT NOT NULL,
    raw_bytes         INTEGER NOT NULL,
    stored_bytes      INTEGER NOT NULL,
    ref_count         INTEGER NOT NULL DEFAULT 1,
    created_at        INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS sync_remotes (
    remote_id         TEXT PRIMARY KEY,
    name              TEXT NOT NULL,
    driver            TEXT NOT NULL,
    config_encrypted  BLOB NOT NULL,
    e2e_enabled       INTEGER NOT NULL DEFAULT 1,
    enabled           INTEGER NOT NULL DEFAULT 1
);

CREATE TABLE IF NOT EXISTS sync_refs (
    remote_id         TEXT NOT NULL REFERENCES sync_remotes(remote_id) ON DELETE CASCADE,
    game_id           TEXT NOT NULL REFERENCES games(game_id) ON DELETE CASCADE,
    branch_name       TEXT NOT NULL,
    remote_tip_id     TEXT,
    last_synced_at    INTEGER,
    PRIMARY KEY (remote_id, game_id, branch_name)
);

CREATE TABLE IF NOT EXISTS rule_suggestions (
    suggestion_id     TEXT PRIMARY KEY,
    game_id           TEXT NOT NULL REFERENCES games(game_id) ON DELETE CASCADE,
    session_id        TEXT NOT NULL,
    proposed_yaml     TEXT NOT NULL,
    summary_json      TEXT NOT NULL,
    status            TEXT NOT NULL DEFAULT 'pending',
    created_at        INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS pending_operations (
    op_id             TEXT PRIMARY KEY,
    game_id           TEXT NOT NULL REFERENCES games(game_id) ON DELETE CASCADE,
    op_kind           TEXT NOT NULL,
    pre_snapshot_id   TEXT NOT NULL,
    target_snapshot   TEXT NOT NULL,
    staging_dir       TEXT NOT NULL,
    created_at        INTEGER NOT NULL
);
"#;

pub fn configure_and_migrate(conn: &mut Connection) -> Result<(), VaultError> {
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = FULL;
         PRAGMA foreign_keys = ON;
         PRAGMA busy_timeout = 5000;
         PRAGMA temp_store = MEMORY;",
    )?;

    let has_table: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='schema_migrations')",
        [],
        |row| row.get(0),
    )?;

    let current_ver: i64 = if has_table {
        conn.query_row(
            "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
            [],
            |row| row.get(0),
        )?
    } else {
        0
    };

    if current_ver < 1 {
        let tx = conn.transaction()?;
        tx.execute_batch(MIGRATION_V1_SQL)?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        tx.execute(
            "INSERT OR REPLACE INTO schema_migrations (version, applied_at) VALUES (?1, ?2)",
            rusqlite::params![CURRENT_SCHEMA_VERSION, now],
        )?;
        tx.commit()?;
    }

    Ok(())
}
