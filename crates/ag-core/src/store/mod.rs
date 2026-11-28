//! @ag:role SQLite WAL storage layer, PRAGMA tuning, `output_blobs` persistence, and DB diagnostics.
//! @ag:gotcha Every connection must execute all 6 WAL/cache PRAGMAs immediately on open.

pub mod migrations;

use ag_types::{
    AgError, AgResult, Checkpoint, OutputBlobRef, OutputSliceReport, Session, SessionStatus,
    VerifyStatus,
};
use rusqlite::{Connection, ErrorCode, OptionalExtension};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Starting base port for isolated agent worktrees (`10000 + slot * 100`).
pub const PORT_BASE_START: u16 = 10_000;
/// Port spacing allocated per active worktree slot.
pub const PORT_SLOT_STRIDE: u16 = 100;

/// Health and size statistics collected from SQLite for `ag doctor`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreDiagnostics {
    pub schema_version: u32,
    pub journal_mode: String,
    pub quick_check_ok: bool,
    pub quick_check_messages: Vec<String>,
    pub active_sessions: u64,
    pub active_leases: u64,
    pub expired_leases: u64,
    pub output_blobs_count: u64,
    pub output_blobs_bytes: u64,
}

/// Synchronous SQLite WAL-backed state store for `.ag/state.db`.
#[derive(Debug)]
pub struct Store {
    conn: Connection,
    path: PathBuf,
}

impl Store {
    /// Opens (or creates) the SQLite database at `path` and applies mandatory WAL/cache PRAGMAs.
    ///
    /// # Errors
    /// Returns [`AgError::Storage`] or [`AgError::LockTimeout`] if opening or configuring SQLite fails.
    pub fn open(path: &Path, sqlite_cache_kb: u32) -> AgResult<Self> {
        let span = tracing::info_span!(
            "sqlite_open",
            backend = "direct",
            op = "store.open",
            path = %path.display()
        );
        let _enter = span.enter();

        let conn = Connection::open(path).map_err(map_sqlite_err)?;
        apply_pragmas(&conn, sqlite_cache_kb)?;
        Ok(Self {
            conn,
            path: path.to_path_buf(),
        })
    }

    /// Returns the filesystem path of the backing SQLite database.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Runs all pending schema migrations and returns newly applied version numbers.
    ///
    /// # Errors
    /// Returns [`AgError::Storage`] or [`AgError::LockTimeout`] if migration fails.
    pub fn migrate(&mut self) -> AgResult<Vec<u32>> {
        let now_ms = current_epoch_ms();
        migrations::run_migrations(&mut self.conn, now_ms)
    }

    /// Returns the currently applied schema version.
    ///
    /// # Errors
    /// Returns [`AgError::Storage`] on query failure.
    pub fn schema_version(&self) -> AgResult<u32> {
        migrations::current_version(&self.conn)
    }

    /// Persists a full command output payload in `output_blobs` and returns its `out_<ulid>` pointer.
    ///
    /// # Errors
    /// Returns [`AgError::Storage`] or [`AgError::LockTimeout`] on insert failure.
    pub fn put_output_blob(
        &self,
        command: &str,
        session_id: Option<&str>,
        content: &str,
        retention_days: u64,
    ) -> AgResult<OutputBlobRef> {
        let id = ag_types::new_prefixed_id("out");
        let now_ms = current_epoch_ms();
        let ttl_ms = i64::try_from(retention_days.saturating_mul(86_400_000)).unwrap_or(i64::MAX);
        let expires_at = now_ms.saturating_add(ttl_ms);
        let byte_len = content.len();
        let byte_len_i64 = i64::try_from(byte_len).unwrap_or(i64::MAX);

        let mut stmt = self
            .conn
            .prepare_cached(
                "INSERT INTO output_blobs (id, command, session_id, content, byte_len, created_at, expires_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            )
            .map_err(map_sqlite_err)?;

        stmt.execute(rusqlite::params![
            &id,
            command,
            session_id,
            content,
            byte_len_i64,
            now_ms,
            expires_at
        ])
        .map_err(map_sqlite_err)?;

        tracing::debug!(blob_id = %id, byte_len, command, "persisted truncated output blob");

        Ok(OutputBlobRef {
            id,
            command: command.to_string(),
            session_id: session_id.map(ToOwned::to_owned),
            byte_len,
            created_at: now_ms,
            expires_at,
        })
    }

    /// Retrieves a UTF-8-safe slice of a previously stored `output_blobs` entry.
    ///
    /// # Errors
    /// Returns [`AgError::Storage`] on query failure.
    pub fn get_output_blob_slice(
        &self,
        id: &str,
        offset: usize,
        limit: Option<usize>,
    ) -> AgResult<Option<String>> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT content FROM output_blobs WHERE id = ?1")
            .map_err(map_sqlite_err)?;

        let content: Option<String> = stmt
            .query_row([id], |row| row.get(0))
            .optional()
            .map_err(map_sqlite_err)?;

        let Some(full) = content else {
            return Ok(None);
        };

        if offset >= full.len() {
            return Ok(Some(String::new()));
        }

        let mut start = offset;
        while start < full.len() && !full.is_char_boundary(start) {
            start += 1;
        }

        let end = match limit {
            Some(lim) if lim > 0 => {
                let mut e = start.saturating_add(lim).min(full.len());
                while e > start && !full.is_char_boundary(e) {
                    e -= 1;
                }
                e
            }
            _ => full.len(),
        };

        Ok(Some(full[start..end].to_string()))
    }

    /// Retrieves full metadata + bounded UTF-8 slice for `ag output <ref_id>`.
    ///
    /// # Errors
    /// Returns [`AgError::Storage`] on query failure.
    pub fn get_output_blob_report(
        &self,
        id: &str,
        offset: usize,
        limit: Option<usize>,
    ) -> AgResult<Option<OutputSliceReport>> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT command, content FROM output_blobs WHERE id = ?1")
            .map_err(map_sqlite_err)?;

        let row: Option<(String, String)> = stmt
            .query_row([id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()
            .map_err(map_sqlite_err)?;

        let Some((command, full)) = row else {
            return Ok(None);
        };

        let total_bytes = full.len();
        if offset >= total_bytes {
            return Ok(Some(OutputSliceReport {
                ref_id: id.to_string(),
                command,
                total_bytes,
                offset,
                returned_bytes: 0,
                eof: true,
                content: String::new(),
            }));
        }

        let mut start = offset;
        while start < total_bytes && !full.is_char_boundary(start) {
            start += 1;
        }

        let end = match limit {
            Some(lim) if lim > 0 => {
                let mut e = start.saturating_add(lim).min(total_bytes);
                while e > start && !full.is_char_boundary(e) {
                    e -= 1;
                }
                e
            }
            _ => total_bytes,
        };

        let slice = full[start..end].to_string();
        let returned_bytes = slice.len();
        let eof = end >= total_bytes;

        Ok(Some(OutputSliceReport {
            ref_id: id.to_string(),
            command,
            total_bytes,
            offset: start,
            returned_bytes,
            eof,
            content: slice,
        }))
    }

    /// Persists a newly created [`Session`] row.
    ///
    /// # Errors
    /// Returns [`AgError::Storage`] or [`AgError::LockTimeout`] on insert failure.
    pub fn insert_session(&self, session: &Session) -> AgResult<()> {
        let mut stmt = self
            .conn
            .prepare_cached(
                "INSERT INTO sessions (id, agent_id, intent, base_commit, worktree_path, port_base, status, model_name, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            )
            .map_err(map_sqlite_err)?;
        stmt.execute(rusqlite::params![
            &session.id,
            &session.agent_id,
            &session.intent,
            &session.base_commit,
            &session.worktree_path,
            i64::from(session.port_base),
            session_status_to_str(session.status),
            &session.model_name,
            session.created_at,
            session.updated_at,
        ])
        .map_err(map_sqlite_err)?;
        Ok(())
    }

    /// Fetches a single [`Session`] by ID.
    ///
    /// # Errors
    /// Returns [`AgError::Storage`] on query failure.
    pub fn get_session(&self, id: &str) -> AgResult<Option<Session>> {
        let mut stmt = self
            .conn
            .prepare_cached(
                "SELECT id, agent_id, intent, base_commit, worktree_path, port_base, status, model_name, created_at, updated_at
                 FROM sessions WHERE id = ?1",
            )
            .map_err(map_sqlite_err)?;
        stmt.query_row([id], row_to_session)
            .optional()
            .map_err(map_sqlite_err)
    }

    /// Lists sessions ordered by `created_at ASC` (active only unless `include_all` is `true`).
    ///
    /// # Errors
    /// Returns [`AgError::Storage`] on query failure.
    pub fn list_sessions(&self, include_all: bool) -> AgResult<Vec<Session>> {
        let sql = if include_all {
            "SELECT id, agent_id, intent, base_commit, worktree_path, port_base, status, model_name, created_at, updated_at
             FROM sessions ORDER BY created_at ASC"
        } else {
            "SELECT id, agent_id, intent, base_commit, worktree_path, port_base, status, model_name, created_at, updated_at
             FROM sessions WHERE status = 'active' ORDER BY created_at ASC"
        };
        let mut stmt = self.conn.prepare_cached(sql).map_err(map_sqlite_err)?;
        let rows = stmt.query_map([], row_to_session).map_err(map_sqlite_err)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(map_sqlite_err)?);
        }
        Ok(out)
    }

    /// Returns the number of currently active sessions.
    ///
    /// # Errors
    /// Returns [`AgError::Storage`] on query failure.
    pub fn count_active_sessions(&self) -> AgResult<usize> {
        let count = query_u64(
            &self.conn,
            "SELECT COUNT(*) FROM sessions WHERE status = 'active'",
            [],
        )?;
        Ok(usize::try_from(count).unwrap_or(usize::MAX))
    }

    /// Allocates the lowest unused deterministic `AG_PORT_BASE` slot (`10000 + slot * 100`).
    ///
    /// # Errors
    /// Returns [`AgError::Storage`] on query failure.
    pub fn allocate_port_base(&self) -> AgResult<u16> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT port_base FROM sessions WHERE status = 'active'")
            .map_err(map_sqlite_err)?;
        let rows = stmt
            .query_map([], |r| r.get::<_, i64>(0))
            .map_err(map_sqlite_err)?;
        let mut used = BTreeSet::new();
        for row in rows {
            if let Ok(port) = u16::try_from(row.map_err(map_sqlite_err)?) {
                used.insert(port);
            }
        }
        let mut slot: u16 = 0;
        loop {
            let candidate = PORT_BASE_START.saturating_add(slot.saturating_mul(PORT_SLOT_STRIDE));
            if !used.contains(&candidate) {
                return Ok(candidate);
            }
            slot = slot.saturating_add(1);
        }
    }

    /// Updates a session's lifecycle status and `updated_at` timestamp.
    ///
    /// # Errors
    /// Returns [`AgError::Storage`] or [`AgError::LockTimeout`] on update failure.
    pub fn update_session_status(&self, id: &str, status: SessionStatus) -> AgResult<()> {
        let now_ms = current_epoch_ms();
        self.conn
            .execute(
                "UPDATE sessions SET status = ?1, updated_at = ?2 WHERE id = ?3",
                rusqlite::params![session_status_to_str(status), now_ms, id],
            )
            .map_err(map_sqlite_err)?;
        Ok(())
    }

    /// Returns the next monotonic checkpoint sequence number (`1`, `2`, ...) for `session_id`.
    ///
    /// # Errors
    /// Returns [`AgError::Storage`] on query failure.
    pub fn next_checkpoint_seq(&self, session_id: &str) -> AgResult<u32> {
        let max_seq: Option<i64> = self
            .conn
            .query_row(
                "SELECT MAX(seq) FROM checkpoints WHERE session_id = ?1",
                [session_id],
                |row| row.get(0),
            )
            .map_err(map_sqlite_err)?;
        let next = max_seq.unwrap_or(0).saturating_add(1);
        u32::try_from(next).map_err(|_| AgError::Storage {
            message: format!("checkpoint sequence overflow: {next}"),
        })
    }

    /// Persists a newly created [`Checkpoint`] row.
    ///
    /// # Errors
    /// Returns [`AgError::Storage`] or [`AgError::LockTimeout`] on insert failure.
    pub fn insert_checkpoint(&self, ckpt: &Checkpoint) -> AgResult<()> {
        let mut stmt = self
            .conn
            .prepare_cached(
                "INSERT INTO checkpoints (id, session_id, seq, git_commit, intent_note, files_changed, diff_bytes, verify_status, verify_log_ref, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            )
            .map_err(map_sqlite_err)?;
        stmt.execute(rusqlite::params![
            &ckpt.id,
            &ckpt.session_id,
            i64::from(ckpt.seq),
            &ckpt.git_commit,
            &ckpt.intent_note,
            i64::from(ckpt.files_changed),
            i64::try_from(ckpt.diff_bytes).unwrap_or(i64::MAX),
            verify_status_to_str(ckpt.verify_status),
            &ckpt.verify_log_ref,
            ckpt.created_at,
        ])
        .map_err(map_sqlite_err)?;
        Ok(())
    }

    /// Lists all checkpoints for `session_id` ordered by `seq ASC`.
    ///
    /// # Errors
    /// Returns [`AgError::Storage`] on query failure.
    pub fn list_checkpoints(&self, session_id: &str) -> AgResult<Vec<Checkpoint>> {
        let mut stmt = self
            .conn
            .prepare_cached(
                "SELECT id, session_id, seq, git_commit, intent_note, files_changed, diff_bytes, verify_status, verify_log_ref, created_at
                 FROM checkpoints WHERE session_id = ?1 ORDER BY seq ASC",
            )
            .map_err(map_sqlite_err)?;
        let rows = stmt
            .query_map([session_id], row_to_checkpoint)
            .map_err(map_sqlite_err)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(map_sqlite_err)?);
        }
        Ok(out)
    }

    /// Returns the most recent checkpoint for `session_id`, if any.
    ///
    /// # Errors
    /// Returns [`AgError::Storage`] on query failure.
    pub fn get_latest_checkpoint(&self, session_id: &str) -> AgResult<Option<Checkpoint>> {
        let mut stmt = self
            .conn
            .prepare_cached(
                "SELECT id, session_id, seq, git_commit, intent_note, files_changed, diff_bytes, verify_status, verify_log_ref, created_at
                 FROM checkpoints WHERE session_id = ?1 ORDER BY seq DESC LIMIT 1",
            )
            .map_err(map_sqlite_err)?;
        stmt.query_row([session_id], row_to_checkpoint)
            .optional()
            .map_err(map_sqlite_err)
    }

    /// Fetches a checkpoint by `(session_id, seq)`.
    ///
    /// # Errors
    /// Returns [`AgError::Storage`] on query failure.
    pub fn get_checkpoint_by_seq(
        &self,
        session_id: &str,
        seq: u32,
    ) -> AgResult<Option<Checkpoint>> {
        let mut stmt = self
            .conn
            .prepare_cached(
                "SELECT id, session_id, seq, git_commit, intent_note, files_changed, diff_bytes, verify_status, verify_log_ref, created_at
                 FROM checkpoints WHERE session_id = ?1 AND seq = ?2",
            )
            .map_err(map_sqlite_err)?;
        stmt.query_row(
            rusqlite::params![session_id, i64::from(seq)],
            row_to_checkpoint,
        )
        .optional()
        .map_err(map_sqlite_err)
    }

    /// Fetches a checkpoint by its ULID `id`.
    ///
    /// # Errors
    /// Returns [`AgError::Storage`] on query failure.
    pub fn get_checkpoint_by_id(&self, id: &str) -> AgResult<Option<Checkpoint>> {
        let mut stmt = self
            .conn
            .prepare_cached(
                "SELECT id, session_id, seq, git_commit, intent_note, files_changed, diff_bytes, verify_status, verify_log_ref, created_at
                 FROM checkpoints WHERE id = ?1",
            )
            .map_err(map_sqlite_err)?;
        stmt.query_row([id], row_to_checkpoint)
            .optional()
            .map_err(map_sqlite_err)
    }

    /// Updates a checkpoint's verification status and linked `output_blobs` reference.
    ///
    /// # Errors
    /// Returns [`AgError::Storage`] or [`AgError::LockTimeout`] on update failure.
    pub fn update_checkpoint_verify(
        &self,
        checkpoint_id: &str,
        status: VerifyStatus,
        log_ref: Option<&str>,
    ) -> AgResult<()> {
        self.conn
            .execute(
                "UPDATE checkpoints SET verify_status = ?1, verify_log_ref = ?2 WHERE id = ?3",
                rusqlite::params![verify_status_to_str(status), log_ref, checkpoint_id],
            )
            .map_err(map_sqlite_err)?;
        Ok(())
    }

    /// Deletes expired `output_blobs` rows and returns how many rows were removed.
    ///
    /// # Errors
    /// Returns [`AgError::Storage`] or [`AgError::LockTimeout`] on delete failure.
    pub fn prune_expired_output_blobs(&self) -> AgResult<usize> {
        let now_ms = current_epoch_ms();
        let removed = self
            .conn
            .execute(
                "DELETE FROM output_blobs WHERE expires_at <= ?1",
                rusqlite::params![now_ms],
            )
            .map_err(map_sqlite_err)?;
        Ok(removed)
    }

    /// Runs `PRAGMA wal_checkpoint(PASSIVE)` and returns `(busy, log_frames, checkpointed_frames)`.
    ///
    /// # Errors
    /// Returns [`AgError::Storage`] or [`AgError::LockTimeout`] if checkpointing fails.
    pub fn wal_checkpoint_passive(&self) -> AgResult<(i32, i32, i32)> {
        self.conn
            .query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
            .map_err(map_sqlite_err)
    }

    /// Returns active session IDs (used by `ag doctor` to detect orphaned worktrees).
    ///
    /// # Errors
    /// Returns [`AgError::Storage`] on query failure.
    pub fn active_session_ids(&self) -> AgResult<Vec<String>> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT id FROM sessions WHERE status = 'active'")
            .map_err(map_sqlite_err)?;
        let rows = stmt
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(map_sqlite_err)?;
        let mut ids = Vec::new();
        for row in rows {
            ids.push(row.map_err(map_sqlite_err)?);
        }
        Ok(ids)
    }

    /// Collects SQLite health diagnostics (`PRAGMA quick_check`, schema version, leases, blobs).
    ///
    /// # Errors
    /// Returns [`AgError::Storage`] or [`AgError::LockTimeout`] if queries fail.
    pub fn diagnostics(&self) -> AgResult<StoreDiagnostics> {
        let schema_version = self.schema_version()?;
        let journal_mode: String = self
            .conn
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .map_err(map_sqlite_err)?;

        let mut qc_stmt = self
            .conn
            .prepare("PRAGMA quick_check")
            .map_err(map_sqlite_err)?;
        let qc_rows = qc_stmt
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(map_sqlite_err)?;
        let mut quick_check_messages = Vec::new();
        for row in qc_rows {
            quick_check_messages.push(row.map_err(map_sqlite_err)?);
        }
        let quick_check_ok = quick_check_messages.len() == 1
            && quick_check_messages
                .first()
                .is_some_and(|m| m.eq_ignore_ascii_case("ok"));

        let now_ms = current_epoch_ms();
        let active_sessions = if schema_version >= 1 {
            query_u64(
                &self.conn,
                "SELECT COUNT(*) FROM sessions WHERE status = 'active'",
                [],
            )?
        } else {
            0
        };
        let active_leases = if schema_version >= 1 {
            query_u64(
                &self.conn,
                "SELECT COUNT(*) FROM leases WHERE expires_at > ?1",
                rusqlite::params![now_ms],
            )?
        } else {
            0
        };
        let expired_leases = if schema_version >= 1 {
            query_u64(
                &self.conn,
                "SELECT COUNT(*) FROM leases WHERE expires_at <= ?1",
                rusqlite::params![now_ms],
            )?
        } else {
            0
        };
        let output_blobs_count = if schema_version >= 1 {
            query_u64(&self.conn, "SELECT COUNT(*) FROM output_blobs", [])?
        } else {
            0
        };
        let output_blobs_bytes = if schema_version >= 1 {
            query_u64(
                &self.conn,
                "SELECT COALESCE(SUM(byte_len), 0) FROM output_blobs",
                [],
            )?
        } else {
            0
        };

        Ok(StoreDiagnostics {
            schema_version,
            journal_mode,
            quick_check_ok,
            quick_check_messages,
            active_sessions,
            active_leases,
            expired_leases,
            output_blobs_count,
            output_blobs_bytes,
        })
    }
}

fn apply_pragmas(conn: &Connection, sqlite_cache_kb: u32) -> AgResult<()> {
    let cache_kb = i64::from(sqlite_cache_kb);
    let pragmas = format!(
        "PRAGMA journal_mode = WAL;\n\
         PRAGMA synchronous = NORMAL;\n\
         PRAGMA busy_timeout = 3000;\n\
         PRAGMA foreign_keys = ON;\n\
         PRAGMA temp_store = MEMORY;\n\
         PRAGMA cache_size = -{cache_kb};"
    );
    conn.execute_batch(&pragmas).map_err(map_sqlite_err)?;
    Ok(())
}

fn query_u64<P: rusqlite::Params>(conn: &Connection, sql: &str, params: P) -> AgResult<u64> {
    let count: i64 = conn
        .query_row(sql, params, |row| row.get(0))
        .map_err(map_sqlite_err)?;
    Ok(u64::try_from(count.max(0)).unwrap_or(0))
}

const fn session_status_to_str(status: SessionStatus) -> &'static str {
    match status {
        SessionStatus::Active => "active",
        SessionStatus::Promoted => "promoted",
        SessionStatus::Discarded => "discarded",
    }
}

fn parse_session_status(raw: &str) -> SessionStatus {
    match raw {
        "promoted" => SessionStatus::Promoted,
        "discarded" => SessionStatus::Discarded,
        _ => SessionStatus::Active,
    }
}

const fn verify_status_to_str(status: VerifyStatus) -> &'static str {
    match status {
        VerifyStatus::Pending => "pending",
        VerifyStatus::Passed => "passed",
        VerifyStatus::Failed => "failed",
        VerifyStatus::Skipped => "skipped",
    }
}

fn parse_verify_status(raw: &str) -> VerifyStatus {
    match raw {
        "passed" => VerifyStatus::Passed,
        "failed" => VerifyStatus::Failed,
        "skipped" => VerifyStatus::Skipped,
        _ => VerifyStatus::Pending,
    }
}

fn row_to_session(row: &rusqlite::Row<'_>) -> rusqlite::Result<Session> {
    let port_i64: i64 = row.get(5)?;
    let status_raw: String = row.get(6)?;
    Ok(Session {
        id: row.get(0)?,
        agent_id: row.get(1)?,
        intent: row.get(2)?,
        base_commit: row.get(3)?,
        worktree_path: row.get(4)?,
        port_base: u16::try_from(port_i64).unwrap_or(PORT_BASE_START),
        status: parse_session_status(&status_raw),
        model_name: row.get(7)?,
        created_at: row.get(8)?,
        updated_at: row.get(9)?,
    })
}

fn row_to_checkpoint(row: &rusqlite::Row<'_>) -> rusqlite::Result<Checkpoint> {
    let seq_i64: i64 = row.get(2)?;
    let files_i64: i64 = row.get(5)?;
    let diff_i64: i64 = row.get(6)?;
    let verify_raw: String = row.get(7)?;
    Ok(Checkpoint {
        id: row.get(0)?,
        session_id: row.get(1)?,
        seq: u32::try_from(seq_i64.max(0)).unwrap_or(0),
        git_commit: row.get(3)?,
        intent_note: row.get(4)?,
        files_changed: u32::try_from(files_i64.max(0)).unwrap_or(0),
        diff_bytes: u64::try_from(diff_i64.max(0)).unwrap_or(0),
        verify_status: parse_verify_status(&verify_raw),
        verify_log_ref: row.get(8)?,
        created_at: row.get(9)?,
    })
}

/// Maps `rusqlite::Error` into `AgError::LockTimeout` (exit `8`) or `AgError::Storage`.
#[allow(clippy::needless_pass_by_value)]
pub(crate) fn map_sqlite_err(err: rusqlite::Error) -> AgError {
    if let Some(code) = err.sqlite_error_code() {
        if matches!(code, ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked) {
            return AgError::LockTimeout {
                message: err.to_string(),
            };
        }
    }
    AgError::Storage {
        message: err.to_string(),
    }
}

/// Current wall-clock timestamp in Unix epoch milliseconds.
#[must_use]
pub fn current_epoch_ms() -> i64 {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    i64::try_from(dur.as_millis()).unwrap_or(i64::MAX)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn store_applies_wal_pragmas_and_migrations() {
        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("state.db");

        let mut store = Store::open(&db_path, 4096).unwrap();
        let applied = store.migrate().unwrap();
        assert_eq!(applied, vec![1]);

        // Re-running migrations is idempotent
        let applied_again = store.migrate().unwrap();
        assert_eq!(applied_again, Vec::<u32>::new());

        let diag = store.diagnostics().unwrap();
        assert_eq!(diag.schema_version, migrations::LATEST_SCHEMA_VERSION);
        assert_eq!(diag.journal_mode.to_ascii_lowercase(), "wal");
        assert!(diag.quick_check_ok);
    }

    #[test]
    fn output_blobs_round_trip_and_slice() {
        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("state.db");

        let mut store = Store::open(&db_path, 4096).unwrap();
        store.migrate().unwrap();

        let blob = store
            .put_output_blob("doctor.config", None, "hello 🦀 world!", 7)
            .unwrap();
        assert!(blob.id.starts_with("out_"));
        assert_eq!(blob.byte_len, "hello 🦀 world!".len());

        let full = store.get_output_blob_slice(&blob.id, 0, None).unwrap();
        assert_eq!(full.as_deref(), Some("hello 🦀 world!"));

        let slice = store.get_output_blob_slice(&blob.id, 0, Some(8)).unwrap();
        assert!(slice.is_some());
        assert!(slice.as_deref().unwrap().len() <= 8);
    }
}
