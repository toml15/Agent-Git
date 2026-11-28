//! @ag:role SQLite WAL storage layer, PRAGMA tuning, `output_blobs` persistence, and DB diagnostics.
//! @ag:gotcha Every connection must execute all 6 WAL/cache PRAGMAs immediately on open.

pub mod migrations;

use ag_types::{AgError, AgResult, OutputBlobRef};
use rusqlite::{Connection, ErrorCode, OptionalExtension};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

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
