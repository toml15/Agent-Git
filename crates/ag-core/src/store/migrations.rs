//! @ag:role Versioned SQLite DDL migrations implementing the canonical schema in `docs/DATA_AND_PROTOCOL.md`.
//! @ag:gotcha Migrations run inside an explicit transaction and must remain strictly idempotent.

use ag_types::{AgError, AgResult};
use rusqlite::Connection;

/// Current latest schema version managed by `ag-core`.
pub const LATEST_SCHEMA_VERSION: u32 = 1;

const MIGRATION_V1: &str = r"
CREATE TABLE IF NOT EXISTS schema_migrations (
    version     INTEGER PRIMARY KEY,
    applied_at  INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS sessions (
    id              TEXT PRIMARY KEY,
    agent_id        TEXT NOT NULL,
    intent          TEXT NOT NULL,
    base_commit     TEXT NOT NULL,
    worktree_path   TEXT NOT NULL,
    port_base       INTEGER NOT NULL,
    status          TEXT NOT NULL,
    model_name      TEXT,
    created_at      INTEGER NOT NULL,
    updated_at      INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS checkpoints (
    id              TEXT PRIMARY KEY,
    session_id      TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    seq             INTEGER NOT NULL,
    git_commit      TEXT NOT NULL,
    intent_note     TEXT NOT NULL,
    files_changed   INTEGER NOT NULL,
    diff_bytes      INTEGER NOT NULL,
    verify_status   TEXT NOT NULL DEFAULT 'pending',
    verify_log_ref  TEXT,
    created_at      INTEGER NOT NULL,
    UNIQUE(session_id, seq)
);

CREATE TABLE IF NOT EXISTS leases (
    id              TEXT PRIMARY KEY,
    session_id      TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    file_path       TEXT NOT NULL,
    symbol_name     TEXT,
    intent          TEXT NOT NULL,
    acquired_at     INTEGER NOT NULL,
    expires_at      INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_leases_path ON leases(file_path, expires_at);

CREATE TABLE IF NOT EXISTS events (
    seq             INTEGER PRIMARY KEY AUTOINCREMENT,
    topic           TEXT NOT NULL,
    sender_session  TEXT NOT NULL,
    checkpoint_ref  TEXT,
    payload_json    TEXT NOT NULL,
    created_at      INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_events_topic ON events(topic, seq);

CREATE TABLE IF NOT EXISTS conflict_tickets (
    id              TEXT PRIMARY KEY,
    file_path       TEXT NOT NULL,
    session_a       TEXT NOT NULL,
    session_b       TEXT NOT NULL,
    status          TEXT NOT NULL,
    rounds_used     INTEGER NOT NULL DEFAULT 0,
    max_rounds      INTEGER NOT NULL DEFAULT 2,
    messages_json   TEXT NOT NULL DEFAULT '[]',
    created_at      INTEGER NOT NULL,
    updated_at      INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS output_blobs (
    id              TEXT PRIMARY KEY,
    command         TEXT NOT NULL,
    session_id      TEXT,
    content         TEXT NOT NULL,
    byte_len        INTEGER NOT NULL,
    created_at      INTEGER NOT NULL,
    expires_at      INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_output_blobs_exp ON output_blobs(expires_at);

CREATE TABLE IF NOT EXISTS metrics (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    command         TEXT NOT NULL,
    backend         TEXT NOT NULL,
    session_id      TEXT,
    duration_us     INTEGER NOT NULL,
    exit_code       INTEGER NOT NULL,
    output_bytes    INTEGER NOT NULL DEFAULT 0,
    raw_est_bytes   INTEGER NOT NULL DEFAULT 0,
    extra_json      TEXT,
    created_at      INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_metrics_cmd ON metrics(command, created_at);
";

/// Applies all pending schema migrations and returns the list of newly applied version numbers.
///
/// # Errors
/// Returns [`AgError::Storage`] or [`AgError::LockTimeout`] if SQLite execution fails.
pub fn run_migrations(conn: &mut Connection, now_ms: i64) -> AgResult<Vec<u32>> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_migrations (version INTEGER PRIMARY KEY, applied_at INTEGER NOT NULL);",
    )
    .map_err(super::map_sqlite_err)?;

    let current = current_version(conn)?;
    let mut applied = Vec::new();

    if current < 1 {
        let tx = conn.transaction().map_err(super::map_sqlite_err)?;
        tx.execute_batch(MIGRATION_V1)
            .map_err(super::map_sqlite_err)?;
        tx.execute(
            "INSERT OR IGNORE INTO schema_migrations (version, applied_at) VALUES (?1, ?2)",
            rusqlite::params![1_i64, now_ms],
        )
        .map_err(super::map_sqlite_err)?;
        tx.commit().map_err(super::map_sqlite_err)?;
        applied.push(1);
    }

    Ok(applied)
}

/// Returns the highest applied schema migration version (`0` if none applied).
///
/// # Errors
/// Returns [`AgError::Storage`] or [`AgError::LockTimeout`] on SQLite query failure.
pub fn current_version(conn: &Connection) -> AgResult<u32> {
    let table_exists: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='schema_migrations')",
            [],
            |row| row.get(0),
        )
        .map_err(super::map_sqlite_err)?;

    if !table_exists {
        return Ok(0);
    }

    let max_ver: Option<i64> = conn
        .query_row("SELECT MAX(version) FROM schema_migrations", [], |row| {
            row.get(0)
        })
        .map_err(super::map_sqlite_err)?;

    match max_ver {
        Some(v) if v >= 0 => u32::try_from(v).map_err(|_| AgError::Storage {
            message: format!("schema version out of range: {v}"),
        }),
        Some(v) => Err(AgError::Storage {
            message: format!("negative schema version: {v}"),
        }),
        None => Ok(0),
    }
}
