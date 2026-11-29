//! @ag:role Stream-pure stdout renderer, token-budget truncation wrapper, and stderr timing emitter.
//! @ag:gotcha Never emit raw truncated JSON fragments; truncated JSON/compact output must remain valid JSON.

use ag_core::output_budget::enforce_output_budget;
use ag_core::store::Store;
use ag_types::{
    AgError, AgResult, AnalyzeReport, BusEvent, BusPollReport, CheckStatus, Checkpoint,
    CheckpointRollbackReport, CommandErrorPayload, CommandOutput, Config, ConflictTicket,
    DiffReport, DoctorReport, InitReport, Lease, LeaseClaimReport, LeaseReleaseReport, MapReport,
    OutputBudget, OutputFormat, OutputSliceReport, PhaseTimings, PromoteReport, Session,
    SessionDiscardReport, SessionStartReport, ShadowMergeReport, StatsReport, VerifyReport,
    WorkspaceSyncReport,
};
#[cfg(feature = "daemon")]
use ag_types::{DaemonActionReport, DaemonStatusReport};
use serde::Serialize;
use serde_json::json;
use std::fmt::Write as _;
use std::io::{self, Write};

/// Rendering options and context shared when emitting structured or human command output.
pub struct RenderContext<'a> {
    pub command: &'a str,
    pub backend: &'a str,
    pub format: OutputFormat,
    pub budget: OutputBudget,
    pub config: &'a Config,
    pub store: Option<&'a Store>,
    pub timings: &'a PhaseTimings,
    pub pre_truncated: bool,
    pub pre_full_ref: Option<&'a str>,
}

/// Measured emission byte statistics returned by [`emit_success`] for local telemetry.
#[derive(Debug, Clone, Copy, Default)]
pub struct EmitStats {
    pub output_bytes: u64,
    pub raw_est_bytes: u64,
    pub truncated: bool,
}

/// Writes a successful command output to `stdout` (and optional `--timing` summary to `stderr`).
///
/// # Errors
/// Returns [`AgError::Io`] or [`AgError::Serialization`] if rendering fails.
pub fn emit_success<T: Serialize>(
    ctx: &RenderContext<'_>,
    data: &T,
    human_text: &str,
) -> AgResult<EmitStats> {
    let show_timing = ctx.config.observability.timing;
    let stats = match ctx.format {
        OutputFormat::Human => {
            let mut rendered = human_text.to_string();
            let raw_len = rendered.len();
            let mut was_truncated = ctx.pre_truncated;
            if ctx.budget.explicit
                && ctx.budget.is_bounded()
                && rendered.len() > ctx.budget.max_bytes
            {
                let truncated = enforce_output_budget(
                    &rendered,
                    ctx.budget,
                    ctx.command,
                    None,
                    ctx.store,
                    ctx.config.limits.max_event_retention_days,
                )?;
                rendered = truncated.content;
                was_truncated = true;
                if let Some(ref_id) = truncated.full_ref {
                    let _ = write!(rendered, "\n[full output stored in {ref_id}]");
                }
            }
            write_stdout_line(&rendered)?;
            EmitStats {
                output_bytes: u64::try_from(rendered.len()).unwrap_or(u64::MAX),
                raw_est_bytes: u64::try_from(raw_len).unwrap_or(u64::MAX),
                truncated: was_truncated,
            }
        }
        OutputFormat::Json | OutputFormat::Compact | OutputFormat::Jsonl => {
            let mut envelope = CommandOutput::ok(ctx.command, ctx.backend, data);
            envelope.truncated = ctx.pre_truncated;
            if let Some(ref_id) = ctx.pre_full_ref {
                envelope.full_ref = Some(ref_id.to_string());
            }
            if show_timing && !ctx.timings.is_empty() {
                envelope = envelope.with_timing(ctx.timings.clone());
            }

            let serialized = serialize_envelope(&envelope, ctx.format)?;
            let raw_len = serialized.len();
            let enforce = matches!(ctx.format, OutputFormat::Compact) || ctx.budget.explicit;
            let mut was_truncated = ctx.pre_truncated;

            let final_json =
                if enforce && ctx.budget.is_bounded() && serialized.len() > ctx.budget.max_bytes {
                    was_truncated = true;
                    let truncated = enforce_output_budget(
                        &serialized,
                        ctx.budget,
                        ctx.command,
                        None,
                        ctx.store,
                        ctx.config.limits.max_event_retention_days,
                    )?;

                    // Build a compact, strictly valid JSON envelope with a bounded preview and full_ref pointer.
                    let preview_cap = ctx.budget.max_bytes.saturating_sub(180).max(32);
                    let preview_trunc = ag_types::truncate_utf8_to_bytes(&serialized, preview_cap);
                    let mut compact_env = CommandOutput::ok(
                        ctx.command,
                        ctx.backend,
                        json!({
                            "preview": preview_trunc.content,
                            "raw_bytes": truncated.raw_bytes,
                        }),
                    );
                    compact_env.truncated = true;
                    compact_env.full_ref = truncated.full_ref;
                    if show_timing && !ctx.timings.is_empty() {
                        compact_env = compact_env.with_timing(ctx.timings.clone());
                    }
                    serialize_envelope(&compact_env, ctx.format)?
                } else {
                    serialized
                };

            write_stdout_line(&final_json)?;
            EmitStats {
                output_bytes: u64::try_from(final_json.len()).unwrap_or(u64::MAX),
                raw_est_bytes: u64::try_from(raw_len).unwrap_or(u64::MAX),
                truncated: was_truncated,
            }
        }
    };

    if show_timing && !ctx.timings.is_empty() {
        emit_timing_stderr(ctx.timings);
    }

    Ok(stats)
}

/// Emits a structured error (to `stdout` in machine formats, or `stderr` in `human` mode).
pub fn emit_error(
    command: &str,
    backend: &str,
    err: &AgError,
    format: OutputFormat,
    timings: &PhaseTimings,
    show_timing: bool,
) {
    let payload = CommandErrorPayload::from_error(err);

    match format {
        OutputFormat::Human => {
            let mut stderr = io::stderr().lock();
            let _ = writeln!(stderr, "error [{}]: {}", payload.code, payload.message);
            if let Some(hint) = &payload.hint {
                let _ = writeln!(stderr, "hint: {hint}");
            }
        }
        OutputFormat::Json | OutputFormat::Compact | OutputFormat::Jsonl => {
            let mut envelope = CommandOutput::<()>::err(command, backend, payload);
            if show_timing && !timings.is_empty() {
                envelope = envelope.with_timing(timings.clone());
            }
            if let Ok(json_str) = serialize_envelope(&envelope, format) {
                let _ = write_stdout_line(&json_str);
            }
        }
    }

    if show_timing && !timings.is_empty() {
        emit_timing_stderr(timings);
    }
}

/// Formats [`InitReport`] for human-readable terminal display.
#[must_use]
pub fn format_init_human(report: &InitReport) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "Initialized agent-git in {}", report.repo_root);
    let _ = writeln!(out, "  ag_dir:         {}", report.ag_dir);
    let _ = writeln!(
        out,
        "  state_db:       {} (schema v{})",
        report.db_path, report.schema_version
    );
    let _ = writeln!(
        out,
        "  config:         {} ({})",
        report.config_path,
        if report.created_config {
            "created"
        } else {
            "existing preserved"
        }
    );
    let _ = write!(
        out,
        "  git_exclude:    {} ({})",
        report.exclude_path,
        if report.updated_exclude {
            "added .ag/"
        } else {
            "already configured"
        }
    );
    out
}

/// Formats [`DoctorReport`] (and optional resolved config provenance table) for human-readable output.
#[must_use]
pub fn format_doctor_human(report: &DoctorReport) -> String {
    let mut out = String::new();
    let status_banner = if report.healthy {
        "HEALTHY"
    } else {
        "ISSUES FOUND"
    };
    let _ = writeln!(out, "agent-git doctor — {status_banner}");
    if let Some(root) = &report.repo_root {
        let _ = writeln!(out, "Repository: {root}");
    }

    let cf = report.compile_features;
    let _ = writeln!(
        out,
        "Compiled features: daemon={} comms={} mcp={} ast-leases={} shadow-merge={} analyze={} repo-map={}",
        cf.daemon, cf.comms, cf.mcp, cf.ast_leases, cf.shadow_merge, cf.analyze, cf.repo_map
    );

    let _ = writeln!(out, "\nChecks:");
    for check in &report.checks {
        let badge = match check.status {
            CheckStatus::Ok => "OK  ",
            CheckStatus::Warn => "WARN",
            CheckStatus::Fail => "FAIL",
            CheckStatus::Skipped => "SKIP",
        };
        let _ = writeln!(out, "  [{badge}] {:<14} {}", check.name, check.message);
        if let Some(hint) = &check.hint {
            let _ = writeln!(out, "         hint: {hint}");
        }
    }

    if !report.fixes_applied.is_empty() {
        let _ = writeln!(out, "\nFixes applied:");
        for fix in &report.fixes_applied {
            let _ = writeln!(out, "  - {fix}");
        }
    }

    if let Some(entries) = &report.config {
        let _ = writeln!(out, "\nResolved configuration:");
        let _ = writeln!(
            out,
            "  {:<36} {:<20} {:<8} DETAIL",
            "KEY", "VALUE", "SOURCE"
        );
        for entry in entries {
            let detail = entry.detail.as_deref().unwrap_or("-");
            let _ = writeln!(
                out,
                "  {:<36} {:<20} {:<8} {}",
                entry.key,
                entry.value,
                entry.source.label(),
                detail
            );
        }
    }

    out.trim_end().to_string()
}

/// Formats [`SessionStartReport`] for human-readable output.
#[must_use]
pub fn format_session_start_human(report: &SessionStartReport) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "Started session {}", report.session.id);
    let _ = writeln!(out, "  agent:       {}", report.session.agent_id);
    let _ = writeln!(out, "  intent:      {}", report.session.intent);
    let _ = writeln!(out, "  worktree:    {}", report.session.worktree_path);
    let _ = writeln!(out, "  ref:         {}", report.ref_name);
    let _ = writeln!(out, "  base_commit: {}", report.session.base_commit);
    let _ = write!(out, "  port_base:   {}", report.session.port_base);
    out
}

/// Formats a list of [`Session`]s for human-readable output.
#[must_use]
pub fn format_session_list_human(sessions: &[Session]) -> String {
    if sessions.is_empty() {
        return "No sessions found.".to_string();
    }
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{:<32} {:<10} {:<14} {:<6} INTENT",
        "SESSION_ID", "STATUS", "AGENT", "PORT"
    );
    for s in sessions {
        let _ = writeln!(
            out,
            "{:<32} {:<10?} {:<14} {:<6} {}",
            s.id, s.status, s.agent_id, s.port_base, s.intent
        );
    }
    out.trim_end().to_string()
}

/// Formats [`SessionDiscardReport`] for human-readable output.
#[must_use]
pub fn format_session_discard_human(report: &SessionDiscardReport) -> String {
    let mut out = format!(
        "Discarded session {} (worktree_removed={}, ref_deleted={})",
        report.session_id, report.worktree_removed, report.ref_deleted
    );
    if let Some(archive) = &report.archived_ref {
        let _ = write!(out, "\n  archived_ref: {archive}");
    }
    out
}

/// Formats a created [`Checkpoint`] for human-readable output.
#[must_use]
pub fn format_checkpoint_human(ckpt: &Checkpoint) -> String {
    let short_sha = &ckpt.git_commit[..ckpt.git_commit.len().min(10)];
    format!(
        "Created checkpoint #{} ({}) on session {}\n  commit:        {}\n  files_changed: {}\n  diff_bytes:    {}\n  intent:        {}",
        ckpt.seq,
        ckpt.id,
        ckpt.session_id,
        short_sha,
        ckpt.files_changed,
        ckpt.diff_bytes,
        ckpt.intent_note
    )
}

/// Formats a list of [`Checkpoint`]s for human-readable output.
#[must_use]
pub fn format_checkpoint_list_human(checkpoints: &[Checkpoint]) -> String {
    if checkpoints.is_empty() {
        return "No checkpoints found.".to_string();
    }
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{:<5} {:<32} {:<10} {:<8} {:<10} INTENT",
        "SEQ", "CHECKPOINT_ID", "COMMIT", "VERIFY", "FILES/B"
    );
    for c in checkpoints {
        let short_sha = &c.git_commit[..c.git_commit.len().min(8)];
        let stats = format!("{}/{}", c.files_changed, c.diff_bytes);
        let _ = writeln!(
            out,
            "{:<5} {:<32} {:<10} {:<8?} {:<10} {}",
            c.seq, c.id, short_sha, c.verify_status, stats, c.intent_note
        );
    }
    out.trim_end().to_string()
}

/// Formats [`CheckpointRollbackReport`] for human-readable output.
#[must_use]
pub fn format_rollback_human(report: &CheckpointRollbackReport) -> String {
    let short_sha = &report.target_commit[..report.target_commit.len().min(10)];
    let target = match report.target_seq {
        Some(seq) => format!("checkpoint #{seq} ({short_sha})"),
        None => format!("base commit ({short_sha})"),
    };
    format!(
        "Rolled back session {} to {target} ({} file(s) updated)",
        report.session_id, report.files_restored
    )
}

/// Formats [`VerifyReport`] for human-readable output.
#[must_use]
pub fn format_verify_human(report: &VerifyReport) -> String {
    let mut out = String::new();
    let status = if report.passed { "PASSED" } else { "FAILED" };
    let _ = writeln!(
        out,
        "Verify {} for session {} ({:.1} ms)",
        status, report.session_id, report.duration_ms
    );
    for cmd in &report.commands_run {
        let badge = if cmd.passed { "PASS" } else { "FAIL" };
        let _ = writeln!(
            out,
            "  [{badge}] {} (exit={}, {:.1} ms)",
            cmd.command, cmd.exit_code, cmd.duration_ms
        );
    }
    if let Some(tail) = &report.stderr_tail {
        let _ = writeln!(out, "\nOutput tail:\n{tail}");
    }
    if let Some(ref_id) = &report.full_ref {
        let _ = writeln!(
            out,
            "\nFull log ref: {ref_id} (inspect via `ag output {ref_id}`)"
        );
    }
    out.trim_end().to_string()
}

/// Formats [`PromoteReport`] for human-readable output.
#[must_use]
pub fn format_promote_human(report: &PromoteReport) -> String {
    let short_sha = &report.promoted_commit[..report.promoted_commit.len().min(10)];
    format!(
        "Promoted session {} onto `{}` at commit {}\n  verify_status:    {:?}\n  worktree_removed: {}",
        report.session_id,
        report.target_branch,
        short_sha,
        report.verify_status,
        report.worktree_removed
    )
}

/// Formats [`OutputSliceReport`] for human-readable output.
#[must_use]
pub fn format_output_slice_human(report: &OutputSliceReport) -> String {
    report.content.clone()
}

/// Formats [`MapReport`] for human-readable output.
#[must_use]
pub fn format_map_human(report: &MapReport) -> String {
    let mut out = String::new();
    let short_head = &report.map.head[..report.map.head.len().min(7)];
    let _ = writeln!(
        out,
        "Repository map: branch=`{}` head=`{short_head}` tracked={} drift={} missing_annotations={}",
        report.map.branch,
        report.total_tracked_files,
        report.drift_detected,
        report.missing_annotations.len()
    );
    if !report.wrote_files.is_empty() {
        let _ = writeln!(out, "  wrote: {}", report.wrote_files.join(", "));
    }
    if !report.map.active_leases.is_empty() {
        let _ = writeln!(out, "  active leases: {}", report.map.active_leases.len());
    }
    for f in &report.map.files {
        let mut line = format!("  - {}", f.path);
        if let Some(role) = &f.role {
            let _ = write!(line, " — {role}");
        }
        if !f.symbols.is_empty() {
            let _ = write!(line, " [{}]", f.symbols.join(", "));
        }
        let _ = writeln!(out, "{line}");
    }
    out.trim_end().to_string()
}

/// Formats [`DiffReport`] for human-readable output.
#[must_use]
pub fn format_diff_human(report: &DiffReport) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Diff summary for {} (files_changed={}, diff_bytes={}, ast={})",
        report.session_id, report.files_changed, report.diff_bytes, report.ast_enabled
    );
    for f in &report.files {
        let mut line = format!("  [{}] {} ({}B)", f.status, f.path, f.diff_bytes);
        if !f.changed_symbols.is_empty() {
            let _ = write!(line, " symbols: {}", f.changed_symbols.join(", "));
        }
        let _ = writeln!(out, "{line}");
    }
    out.trim_end().to_string()
}

/// Formats [`LeaseClaimReport`] for human-readable output.
#[must_use]
pub fn format_lease_claim_human(report: &LeaseClaimReport) -> String {
    let mut out = format!(
        "Claimed {} lease(s) (overlaps={})",
        report.leases.len(),
        report.overlaps.len()
    );
    for l in &report.leases {
        let sym = l.symbol_name.as_deref().unwrap_or("*");
        let _ = write!(out, "\n  [{}] {}:{} ({})", l.id, l.file_path, sym, l.intent);
    }
    for o in &report.overlaps {
        let sym = o.symbol_name.as_deref().unwrap_or("*");
        let _ = write!(
            out,
            "\n  WARN overlap with {} on {}:{} — \"{}\"",
            o.session_id, o.file_path, sym, o.intent
        );
    }
    out
}

/// Formats [`LeaseReleaseReport`] for human-readable output.
#[must_use]
pub fn format_lease_release_human(report: &LeaseReleaseReport) -> String {
    format!(
        "Released {} lease(s) for session {}",
        report.released_count, report.session_id
    )
}

/// Formats active [`Lease`]s for human-readable output.
#[must_use]
pub fn format_lease_list_human(leases: &[Lease]) -> String {
    if leases.is_empty() {
        return "No active leases.".to_string();
    }
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{:<32} {:<28} {:<16} INTENT",
        "SESSION", "FILE", "SYMBOL"
    );
    for l in leases {
        let sym = l.symbol_name.as_deref().unwrap_or("*");
        let _ = writeln!(
            out,
            "{:<32} {:<28} {:<16} {}",
            l.session_id, l.file_path, sym, l.intent
        );
    }
    out.trim_end().to_string()
}

/// Formats a published [`BusEvent`] for human-readable output.
#[must_use]
pub fn format_bus_publish_human(ev: &BusEvent) -> String {
    format!(
        "Published event seq={} topic={} sender={}",
        ev.seq, ev.topic, ev.sender_session
    )
}

/// Formats [`BusPollReport`] for human-readable output.
#[must_use]
pub fn format_bus_poll_human(report: &BusPollReport) -> String {
    let mut out = format!(
        "Polled {} event(s) (latest_seq={}, truncated={})",
        report.events.len(),
        report.latest_seq,
        report.truncated
    );
    for ev in &report.events {
        let _ = write!(
            out,
            "\n  #{} [{}] from {}: {}",
            ev.seq, ev.topic, ev.sender_session, ev.payload_json
        );
    }
    out
}

/// Formats a single [`ConflictTicket`] for human-readable output.
#[must_use]
pub fn format_ticket_human(t: &ConflictTicket) -> String {
    format!(
        "Ticket {} [{:?}] file={} sessions=({}, {}) rounds={}/{}",
        t.id, t.status, t.file_path, t.session_a, t.session_b, t.rounds_used, t.max_rounds
    )
}

/// Formats a list of [`ConflictTicket`]s for human-readable output.
#[must_use]
pub fn format_ticket_list_human(tickets: &[ConflictTicket]) -> String {
    if tickets.is_empty() {
        return "No conflict tickets found.".to_string();
    }
    let mut out = String::new();
    for t in tickets {
        let _ = writeln!(out, "{}", format_ticket_human(t));
    }
    out.trim_end().to_string()
}

/// Formats [`StatsReport`] for human-readable output.
#[must_use]
pub fn format_stats_human(report: &StatsReport) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "agent-git stats (window={}s, commands={}, checkpoints={}, promotion_rate={:.1}%)",
        report.since_s, report.total_commands, report.total_checkpoints, report.promotion_rate_pct
    );
    let _ = writeln!(
        out,
        "  sessions: active={} promoted={} discarded={} rollbacks={}",
        report.sessions_active,
        report.sessions_promoted,
        report.sessions_discarded,
        report.rollback_events
    );
    let _ = writeln!(
        out,
        "  storage:  db={}B wal={}B",
        report.db_bytes, report.wal_bytes
    );
    let ts = &report.token_savings;
    let _ = writeln!(
        out,
        "  tokens:   emitted={}B raw_est={}B saved={}B (~{} tokens, {:.1}%) truncations={}",
        ts.total_output_bytes,
        ts.total_raw_est_bytes,
        ts.saved_bytes,
        ts.saved_tokens_est,
        ts.savings_pct,
        ts.truncation_events
    );
    if !report.latency_by_command.is_empty() {
        let _ = writeln!(out, "\nLatency (ms):");
        for l in &report.latency_by_command {
            let _ = writeln!(
                out,
                "  {:<22} ({:<6}) n={:<4} p50={:.2} p95={:.2} max={:.2}",
                l.command, l.backend, l.count, l.p50_ms, l.p95_ms, l.max_ms
            );
        }
    }
    out.trim_end().to_string()
}

/// Formats [`AnalyzeReport`] for human-readable output.
#[must_use]
pub fn format_analyze_human(report: &AnalyzeReport) -> String {
    let mut out = String::new();
    let scope = report.session_id.as_deref().unwrap_or("all sessions");
    let _ = writeln!(out, "agent-git analyze ({scope})");
    let _ = writeln!(
        out,
        "  verify:  runs={} failures={}",
        report.verify_runs, report.verify_failures
    );
    let _ = writeln!(
        out,
        "  comms:   bus_events={} tickets(open={}, resolved={}, escalated={})",
        report.bus_events_count,
        report.tickets_open,
        report.tickets_resolved,
        report.tickets_escalated
    );
    if !report.phase_ms.is_empty() {
        let _ = writeln!(out, "  phases (ms):");
        for (phase, ms) in &report.phase_ms {
            let _ = writeln!(out, "    {phase:<12} {ms:.2}");
        }
    }
    if !report.hotspots.is_empty() {
        let _ = writeln!(out, "  hotspots:");
        for h in &report.hotspots {
            let _ = writeln!(
                out,
                "    {} (claims={}, tickets={})",
                h.file_path, h.claim_count, h.ticket_count
            );
        }
    }
    out.trim_end().to_string()
}

/// Formats [`ShadowMergeReport`] for human-readable output.
#[must_use]
pub fn format_shadow_merge_human(report: &ShadowMergeReport) -> String {
    let mut out = format!(
        "Shadow-merge checked {} session(s) ({} pair(s)): {} conflict(s)",
        report.sessions_checked,
        report.pairs_checked,
        report.conflicts.len()
    );
    for c in &report.conflicts {
        let syms = if c.symbols.is_empty() {
            String::new()
        } else {
            format!(" [{}]", c.symbols.join(", "))
        };
        let tkt = c
            .ticket_id
            .as_deref()
            .map_or(String::new(), |id| format!(" ticket={id}"));
        let _ = write!(
            out,
            "\n  CONFLICT {} between {} and {}{syms}{tkt}",
            c.file_path, c.session_a, c.session_b
        );
    }
    out
}

/// Formats [`DaemonStatusReport`] for human-readable output.
#[cfg(feature = "daemon")]
#[must_use]
pub fn format_daemon_status_human(report: &DaemonStatusReport) -> String {
    if report.running {
        format!(
            "Daemon RUNNING (pid={}, uptime={}s, clients={}, shadow_merge={}, idle_timeout={}s)\n  endpoint: {}",
            report.pid.unwrap_or(0),
            report.uptime_s.unwrap_or(0),
            report.connected_clients.unwrap_or(0),
            report.shadow_merge_enabled,
            report.idle_timeout_s,
            report.endpoint
        )
    } else {
        format!("Daemon STOPPED\n  endpoint: {}", report.endpoint)
    }
}

/// Formats [`DaemonActionReport`] for human-readable output.
#[cfg(feature = "daemon")]
#[must_use]
pub fn format_daemon_action_human(report: &DaemonActionReport) -> String {
    format!(
        "Daemon {}: {} (running={}, pid={:?})\n  endpoint: {}",
        report.action, report.message, report.running, report.pid, report.endpoint
    )
}

/// Formats [`WorkspaceSyncReport`] for human-readable output.
#[must_use]
pub fn format_workspace_sync_human(report: &WorkspaceSyncReport) -> String {
    let short_sha = &report.peer_commit[..report.peer_commit.len().min(10)];
    if report.merged_cleanly {
        format!(
            "Synced session {} cleanly with {} ({} file(s) updated)",
            report.session_id, short_sha, report.files_updated
        )
    } else {
        format!(
            "Synced session {} with {} ({} file(s) updated, {} conflict(s): {})",
            report.session_id,
            short_sha,
            report.files_updated,
            report.conflicts.len(),
            report.conflicts.join(", ")
        )
    }
}

/// Emits a single streamed [`BusEvent`] line immediately to `stdout` for `ag bus poll --follow`.
///
/// # Errors
/// Returns [`AgError::Serialization`] or [`AgError::Io`] on write failure.
pub fn emit_stream_event(ev: &BusEvent, format: OutputFormat) -> AgResult<()> {
    let line = match format {
        OutputFormat::Human => format!(
            "#{} [{}] from {}: {}",
            ev.seq, ev.topic, ev.sender_session, ev.payload_json
        ),
        OutputFormat::Json | OutputFormat::Jsonl | OutputFormat::Compact => {
            serde_json::to_string(ev).map_err(|err| AgError::Serialization {
                message: err.to_string(),
            })?
        }
    };
    write_stdout_line(&line)
}

fn serialize_envelope<T: Serialize>(
    envelope: &CommandOutput<T>,
    format: OutputFormat,
) -> AgResult<String> {
    let res = match format {
        OutputFormat::Json => serde_json::to_string_pretty(envelope),
        OutputFormat::Compact | OutputFormat::Jsonl | OutputFormat::Human => {
            serde_json::to_string(envelope)
        }
    };
    res.map_err(|err| AgError::Serialization {
        message: err.to_string(),
    })
}

fn write_stdout_line(text: &str) -> AgResult<()> {
    let mut stdout = io::stdout().lock();
    writeln!(stdout, "{text}").map_err(|err| AgError::io("writing stdout", err))?;
    stdout
        .flush()
        .map_err(|err| AgError::io("flushing stdout", err))
}

fn emit_timing_stderr(timings: &PhaseTimings) {
    let parts: Vec<String> = timings
        .phases_ms
        .iter()
        .map(|(k, v)| format!("{k}={v:.3}ms"))
        .collect();
    let mut stderr = io::stderr().lock();
    let _ = writeln!(stderr, "[timing] {}", parts.join(" "));
}
