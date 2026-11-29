//! @ag:role Local telemetry aggregation (`ag stats`), token-savings calculation, and session post-mortem (`ag analyze`).
//! @ag:gotcha Read-only over SQLite `metrics`, `sessions`, `checkpoints`, `leases`, `events`, and `conflict_tickets`.

use ag_types::{
    AgError, AgResult, AnalyzeReport, CommandLatencyStats, StatsReport, TokenSavingsStats,
};
use std::collections::BTreeMap;
use std::path::Path;

use crate::repo::RepoContext;
use crate::store::{current_epoch_ms, Store};

/// Parses a human duration string (`7d`, `24h`, `30m`, `60s`, or raw seconds) into seconds.
///
/// # Errors
/// Returns [`AgError::Usage`] if the duration format is invalid.
pub fn parse_duration_secs(raw: &str) -> AgResult<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AgError::Usage {
            message: "empty duration string".to_string(),
        });
    }

    let (num_str, multiplier) = if let Some(n) = trimmed.strip_suffix('d') {
        (n, 86_400_u64)
    } else if let Some(n) = trimmed.strip_suffix('h') {
        (n, 3_600_u64)
    } else if let Some(n) = trimmed.strip_suffix('m') {
        (n, 60_u64)
    } else if let Some(n) = trimmed.strip_suffix('s') {
        (n, 1_u64)
    } else {
        (trimmed, 1_u64)
    };

    let val = num_str.parse::<u64>().map_err(|_| AgError::Usage {
        message: format!("invalid duration `{raw}`; expected e.g. `7d`, `24h`, `30m`, or `60s`"),
    })?;
    Ok(val.saturating_mul(multiplier))
}

/// Computes `ag stats [--since <duration>]` from SQLite telemetry and runtime files.
///
/// # Errors
/// Returns [`AgError::Storage`] on SQLite query failure.
pub fn compute_stats(ctx: &RepoContext, store: &Store, since_s: u64) -> AgResult<StatsReport> {
    let now_ms = current_epoch_ms();
    let window_ms = i64::try_from(since_s.saturating_mul(1_000)).unwrap_or(i64::MAX);
    let cutoff_ms = now_ms.saturating_sub(window_ms);

    let rows = store.query_metrics_since(cutoff_ms)?;
    let total_commands = u64::try_from(rows.len()).unwrap_or(0);

    let mut groups: BTreeMap<(String, String), Vec<u64>> = BTreeMap::new();
    let mut total_output_bytes: u64 = 0;
    let mut total_raw_est_bytes: u64 = 0;
    let mut truncation_events: u64 = 0;
    let mut rollback_events: u64 = 0;

    for row in &rows {
        groups
            .entry((row.command.clone(), row.backend.clone()))
            .or_default()
            .push(row.duration_us);
        total_output_bytes = total_output_bytes.saturating_add(row.output_bytes);
        total_raw_est_bytes = total_raw_est_bytes.saturating_add(row.raw_est_bytes);

        if row.command == "checkpoint.rollback" {
            rollback_events = rollback_events.saturating_add(1);
        }
        if row
            .extra_json
            .as_deref()
            .is_some_and(|j| j.contains("\"truncated\":true"))
        {
            truncation_events = truncation_events.saturating_add(1);
        }
    }

    let mut latency_by_command = Vec::with_capacity(groups.len());
    for ((command, backend), mut durations_us) in groups {
        durations_us.sort_unstable();
        let count = u64::try_from(durations_us.len()).unwrap_or(0);
        let p50_ms = us_to_ms(percentile(&durations_us, 50));
        let p95_ms = us_to_ms(percentile(&durations_us, 95));
        let max_ms = us_to_ms(*durations_us.last().unwrap_or(&0));
        latency_by_command.push(CommandLatencyStats {
            command,
            backend,
            count,
            p50_ms,
            p95_ms,
            max_ms,
        });
    }

    let (sessions_active, sessions_promoted, sessions_discarded) = store.query_session_counts()?;
    let finished = sessions_promoted.saturating_add(sessions_discarded);
    let promotion_rate_pct = if finished > 0 {
        round2(u64_to_f64(sessions_promoted) * 100.0 / u64_to_f64(finished))
    } else {
        0.0
    };

    let total_checkpoints = store.query_total_checkpoints()?;
    let db_bytes = file_len_or_zero(&ctx.db_path);
    let wal_bytes = file_len_or_zero(&ctx.ag_dir.join("state.db-wal"));

    let saved_bytes = total_raw_est_bytes.saturating_sub(total_output_bytes);
    let saved_tokens_est = saved_bytes / 4;
    let savings_pct = if total_raw_est_bytes > 0 {
        round2(u64_to_f64(saved_bytes) * 100.0 / u64_to_f64(total_raw_est_bytes))
    } else {
        0.0
    };

    Ok(StatsReport {
        since_s,
        total_commands,
        latency_by_command,
        total_checkpoints,
        sessions_promoted,
        sessions_discarded,
        sessions_active,
        promotion_rate_pct,
        rollback_events,
        db_bytes,
        wal_bytes,
        token_savings: TokenSavingsStats {
            total_output_bytes,
            total_raw_est_bytes,
            saved_bytes,
            saved_tokens_est,
            savings_pct,
            truncation_events,
        },
    })
}

/// Computes `ag analyze [session-id]` post-mortem report from local SQLite telemetry and coordination tables.
///
/// # Errors
/// Returns [`AgError::Storage`] on SQLite query failure.
pub fn compute_analyze(store: &Store, session_id: Option<&str>) -> AgResult<AnalyzeReport> {
    let rows = store.query_metrics_for_session(session_id)?;

    let mut phase_ms: BTreeMap<String, f64> = BTreeMap::new();
    let mut verify_runs: u64 = 0;
    let mut verify_failures: u64 = 0;

    for row in &rows {
        let bucket = phase_bucket(&row.command);
        let ms = us_to_ms(row.duration_us);
        *phase_ms.entry(bucket.to_string()).or_insert(0.0) += ms;

        if row.command == "verify.run" {
            verify_runs = verify_runs.saturating_add(1);
            if row.exit_code != 0 {
                verify_failures = verify_failures.saturating_add(1);
            }
        }
    }

    for val in phase_ms.values_mut() {
        *val = round2(*val);
    }

    let hotspots = store.query_conflict_hotspots(session_id)?;
    let bus_events_count = store.query_bus_event_count(session_id)?;
    let (tickets_open, tickets_resolved, tickets_escalated) =
        store.query_ticket_counts(session_id)?;

    Ok(AnalyzeReport {
        session_id: session_id.map(ToOwned::to_owned),
        phase_ms,
        hotspots,
        verify_runs,
        verify_failures,
        bus_events_count,
        tickets_open,
        tickets_resolved,
        tickets_escalated,
    })
}

fn phase_bucket(command: &str) -> &'static str {
    if command.starts_with("verify") {
        "verify"
    } else if command.starts_with("repo.map") || command == "map" {
        "repo_map"
    } else if command.starts_with("session.")
        || command.starts_with("checkpoint.")
        || command.starts_with("diff")
    {
        "git"
    } else if command.starts_with("lease.")
        || command.starts_with("bus.")
        || command.starts_with("ticket.")
    {
        "sqlite"
    } else {
        "other"
    }
}

fn percentile(sorted: &[u64], pct: usize) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let idx = (sorted.len().saturating_sub(1)).saturating_mul(pct) / 100;
    sorted[idx.min(sorted.len() - 1)]
}

fn us_to_ms(us: u64) -> f64 {
    round2(u64_to_f64(us) / 1_000.0)
}

#[allow(clippy::cast_precision_loss)]
fn u64_to_f64(v: u64) -> f64 {
    v as f64
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn file_len_or_zero(path: &Path) -> u64 {
    std::fs::metadata(path).map_or(0, |m| m.len())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn parses_duration_strings() {
        assert_eq!(parse_duration_secs("7d").unwrap(), 7 * 86_400);
        assert_eq!(parse_duration_secs("24h").unwrap(), 24 * 3_600);
        assert_eq!(parse_duration_secs("15m").unwrap(), 900);
        assert_eq!(parse_duration_secs("30s").unwrap(), 30);
        assert_eq!(parse_duration_secs("120").unwrap(), 120);
        assert!(parse_duration_secs("bad").is_err());
    }
}
