//! @ag:role Stream-pure stdout renderer, token-budget truncation wrapper, and stderr timing emitter.
//! @ag:gotcha Never emit raw truncated JSON fragments; truncated JSON/compact output must remain valid JSON.

use ag_core::output_budget::enforce_output_budget;
use ag_core::store::Store;
use ag_types::{
    AgError, AgResult, CheckStatus, Checkpoint, CheckpointRollbackReport, CommandErrorPayload,
    CommandOutput, Config, DoctorReport, InitReport, OutputBudget, OutputFormat, OutputSliceReport,
    PhaseTimings, PromoteReport, Session, SessionDiscardReport, SessionStartReport, VerifyReport,
};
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

/// Writes a successful command output to `stdout` (and optional `--timing` summary to `stderr`).
///
/// # Errors
/// Returns [`AgError::Io`] or [`AgError::Serialization`] if rendering fails.
pub fn emit_success<T: Serialize>(
    ctx: &RenderContext<'_>,
    data: &T,
    human_text: &str,
) -> AgResult<()> {
    let show_timing = ctx.config.observability.timing;

    match ctx.format {
        OutputFormat::Human => {
            let mut rendered = human_text.to_string();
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
                if let Some(ref_id) = truncated.full_ref {
                    let _ = write!(rendered, "\n[full output stored in {ref_id}]");
                }
            }
            write_stdout_line(&rendered)?;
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
            let enforce = matches!(ctx.format, OutputFormat::Compact) || ctx.budget.explicit;

            let final_json =
                if enforce && ctx.budget.is_bounded() && serialized.len() > ctx.budget.max_bytes {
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
        }
    }

    if show_timing && !ctx.timings.is_empty() {
        emit_timing_stderr(ctx.timings);
    }

    Ok(())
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
