//! @ag:role Output budget enforcement that persists overflowing payloads into SQLite `output_blobs`.
//! @ag:gotcha When DB is unavailable (uninitialized repo), still truncates safely with `full_ref = None`.

use ag_types::{truncate_utf8_to_bytes, AgResult, OutputBudget, TruncatedOutput};

use crate::store::Store;

/// Enforces `budget` on `payload`, persisting the full text into `output_blobs` if truncated and `store` is available.
///
/// # Errors
/// Returns [`ag_types::AgError::Storage`] or [`ag_types::AgError::LockTimeout`] if persisting the blob fails.
pub fn enforce_output_budget(
    payload: &str,
    budget: OutputBudget,
    command: &str,
    session_id: Option<&str>,
    store: Option<&Store>,
    retention_days: u64,
) -> AgResult<TruncatedOutput> {
    if !budget.is_bounded() || payload.len() <= budget.max_bytes {
        return Ok(TruncatedOutput {
            content: payload.to_string(),
            truncated: false,
            raw_bytes: payload.len(),
            emitted_bytes: payload.len(),
            full_ref: None,
        });
    }

    let mut truncated = truncate_utf8_to_bytes(payload, budget.max_bytes);
    if let Some(db) = store {
        let blob_ref = db.put_output_blob(command, session_id, payload, retention_days)?;
        truncated.full_ref = Some(blob_ref.id);
    }

    Ok(truncated)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn oversized_output_is_truncated_and_persisted_in_sqlite() {
        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("state.db");
        let mut store = Store::open(&db_path, 4096).unwrap();
        store.migrate().unwrap();

        let big = "line\n".repeat(200);
        let budget = OutputBudget::from_bytes(64, true);

        let result =
            enforce_output_budget(&big, budget, "doctor.run", None, Some(&store), 7).unwrap();
        assert!(result.truncated);
        assert!(result.emitted_bytes <= 64);
        let ref_id = result.full_ref.unwrap();
        assert!(ref_id.starts_with("out_"));

        let restored = store.get_output_blob_slice(&ref_id, 0, None).unwrap();
        assert_eq!(restored.as_deref(), Some(big.as_str()));
    }
}
