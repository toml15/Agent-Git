//! @ag:role Synchronous verification command runner executing user commands inside isolated session worktrees.
//! @ag:gotcha Persists full stdout/stderr into SQLite `output_blobs` and returns bounded `stderr_tail` + `full_ref`.

use ag_types::{
    truncate_utf8_to_bytes, AgError, AgResult, Config, Session, VerifyCommandResult, VerifyReport,
};
use std::fmt::Write as _;
use std::io::Read;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use crate::store::Store;

/// Runs configured `verify.commands` inside `session.worktree_path`, persists full logs, and bounds output.
///
/// # Errors
/// Returns [`AgError::Io`] or [`AgError::Storage`] on process spawn or SQLite write failure.
/// Non-zero command exit codes are represented cleanly as `VerifyReport { passed: false, .. }`.
#[allow(clippy::too_many_lines)]
pub fn run_verify_commands(
    session: &Session,
    checkpoint_id: Option<&str>,
    full_log: bool,
    config: &Config,
    store: &Store,
) -> AgResult<VerifyReport> {
    let span = tracing::info_span!(
        "verify_run",
        session_id = %session.id,
        backend = "direct",
        op = "verify.run",
        commands = config.verify.commands.len()
    );
    let _enter = span.enter();

    let total_start = Instant::now();
    let mut results = Vec::new();
    let mut combined_log = String::new();
    let mut failed_command = None;
    let mut last_failure_stderr = String::new();
    let mut all_passed = true;

    let timeout = Duration::from_secs(config.verify.timeout_s);

    for cmd_str in &config.verify.commands {
        let cmd_start = Instant::now();
        let outcome = execute_single_command(cmd_str, session, timeout)?;
        let elapsed_ms = round_ms(cmd_start.elapsed());

        let _ = writeln!(combined_log, "=== COMMAND: {cmd_str} ===");
        let _ = writeln!(
            combined_log,
            "exit_code={} timed_out={} duration_ms={elapsed_ms:.3}",
            outcome.exit_code, outcome.timed_out
        );
        if !outcome.stdout.is_empty() {
            let _ = writeln!(combined_log, "--- stdout ---\n{}", outcome.stdout);
        }
        if !outcome.stderr.is_empty() {
            let _ = writeln!(combined_log, "--- stderr ---\n{}", outcome.stderr);
        }

        let passed = !outcome.timed_out && outcome.exit_code == 0;
        results.push(VerifyCommandResult {
            command: cmd_str.clone(),
            exit_code: outcome.exit_code,
            passed,
            timed_out: outcome.timed_out,
            duration_ms: elapsed_ms,
        });

        if !passed {
            all_passed = false;
            if failed_command.is_none() {
                failed_command = Some(cmd_str.clone());
            }
            if !outcome.stderr.trim().is_empty() {
                last_failure_stderr.clone_from(&outcome.stderr);
            } else if !outcome.stdout.trim().is_empty() {
                last_failure_stderr.clone_from(&outcome.stdout);
            } else if outcome.timed_out {
                last_failure_stderr = format!(
                    "command timed out after {}s: {cmd_str}",
                    config.verify.timeout_s
                );
            }

            if config.verify.fail_fast {
                break;
            }
        }
    }

    // Persist full verification log into SQLite `output_blobs` whenever any output was captured.
    let full_ref = if combined_log.is_empty() {
        None
    } else {
        let blob = store.put_output_blob(
            "verify.run",
            Some(&session.id),
            &combined_log,
            config.limits.max_event_retention_days,
        )?;
        Some(blob.id)
    };

    let (stderr_tail, truncated) = if all_passed && !full_log {
        (None, false)
    } else if full_log {
        ((!combined_log.is_empty()).then_some(combined_log), false)
    } else {
        let source = if last_failure_stderr.is_empty() {
            combined_log.as_str()
        } else {
            last_failure_stderr.as_str()
        };
        bound_log_tail(
            source,
            config.limits.verify_log_tail_lines,
            config.limits.max_output_bytes,
        )
    };

    Ok(VerifyReport {
        session_id: session.id.clone(),
        checkpoint_id: checkpoint_id.map(ToOwned::to_owned),
        passed: all_passed,
        duration_ms: round_ms(total_start.elapsed()),
        commands_run: results,
        failed_command,
        stderr_tail,
        truncated,
        full_ref,
    })
}

struct CommandOutcome {
    exit_code: i32,
    timed_out: bool,
    stdout: String,
    stderr: String,
}

fn execute_single_command(
    cmd_str: &str,
    session: &Session,
    timeout: Duration,
) -> AgResult<CommandOutcome> {
    let mut cmd = build_shell_command(cmd_str);
    cmd.current_dir(&session.worktree_path)
        .env("AG_SESSION_ID", &session.id)
        .env("AG_PORT_BASE", session.port_base.to_string())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|err| AgError::io(format!("spawning verify command `{cmd_str}`"), err))?;

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    let stdout_handle = thread::spawn(move || -> Vec<u8> {
        let mut buf = Vec::new();
        if let Some(mut pipe) = stdout_pipe {
            let _ = pipe.read_to_end(&mut buf);
        }
        buf
    });

    let stderr_handle = thread::spawn(move || -> Vec<u8> {
        let mut buf = Vec::new();
        if let Some(mut pipe) = stderr_pipe {
            let _ = pipe.read_to_end(&mut buf);
        }
        buf
    });

    let start = Instant::now();
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                if !timeout.is_zero() && start.elapsed() >= timeout {
                    timed_out = true;
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                thread::sleep(Duration::from_millis(10));
            }
            Err(err) => {
                return Err(AgError::io(
                    format!("waiting for verify command `{cmd_str}`"),
                    err,
                ));
            }
        }
    };

    let stdout_bytes = stdout_handle.join().unwrap_or_default();
    let stderr_bytes = stderr_handle.join().unwrap_or_default();

    let exit_code = if timed_out {
        124
    } else {
        status.and_then(|s| s.code()).unwrap_or(1)
    };

    Ok(CommandOutcome {
        exit_code,
        timed_out,
        stdout: String::from_utf8_lossy(&stdout_bytes).into_owned(),
        stderr: String::from_utf8_lossy(&stderr_bytes).into_owned(),
    })
}

#[cfg(windows)]
fn build_shell_command(cmd_str: &str) -> Command {
    use std::os::windows::process::CommandExt;
    let mut cmd = Command::new("cmd");
    // `/S /C "<cmd>"` with `raw_arg` preserves inner quotes cleanly on Windows.
    cmd.raw_arg("/S")
        .raw_arg("/C")
        .raw_arg(format!("\"{cmd_str}\""));
    cmd
}

#[cfg(not(windows))]
fn build_shell_command(cmd_str: &str) -> Command {
    let mut cmd = Command::new("sh");
    cmd.args(["-c", cmd_str]);
    cmd
}

fn bound_log_tail(text: &str, max_lines: usize, max_bytes: usize) -> (Option<String>, bool) {
    if text.is_empty() {
        return (None, false);
    }

    let lines: Vec<&str> = text.lines().collect();
    let mut truncated = false;

    let tail = if max_lines > 0 && lines.len() > max_lines {
        truncated = true;
        lines[lines.len() - max_lines..].join("\n")
    } else {
        text.to_string()
    };

    if max_bytes > 0 && tail.len() > max_bytes {
        let bounded = truncate_utf8_to_bytes(&tail, max_bytes);
        (Some(bounded.content), true)
    } else {
        (Some(tail), truncated)
    }
}

fn round_ms(dur: Duration) -> f64 {
    (dur.as_secs_f64() * 1_000_000.0).round() / 1_000.0
}
