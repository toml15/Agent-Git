//! @ag:role Entry point for the single all-in-one `ag` binary with pure sync fast-path and exit codes.
//! @ag:gotcha Never spin up a tokio runtime in the CLI fast-path and never print diagnostics to stdout.

mod backend;
mod cli;
mod logging;
mod render;

use ag_core::doctor::{run_doctor, DoctorOptions};
use ag_core::repo::{discover_repo, init_repo, RepoContext};
use ag_core::store::Store;
use ag_core::CoordBackend;
use ag_types::{
    AgError, CheckpointCreateRequest, CheckpointRollbackRequest, CompileFeatures, Config, ExitCode,
    OutputBudget, OutputFormat, PhaseTimings, PromoteRequest, ResolvedConfig, SessionStartRequest,
    VerifyRunRequest,
};
use clap::Parser;
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::time::Instant;

use crate::backend::Backend;
use crate::cli::{CheckpointCommand, Cli, Commands, SessionCommand};
use crate::render::RenderContext;

fn main() -> std::process::ExitCode {
    let cli = match Cli::try_parse() {
        Ok(parsed) => parsed,
        Err(err) => {
            // `--help` and `--version` exit 0 cleanly; argument errors exit 2 (USAGE_ERROR).
            let kind = err.kind();
            let _ = err.print();
            return if matches!(
                kind,
                clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion
            ) {
                ExitCode::Ok.into()
            } else {
                ExitCode::UsageError.into()
            };
        }
    };

    run(&cli).into()
}

#[allow(clippy::too_many_lines)]
fn run(cli: &Cli) -> ExitCode {
    let total_start = Instant::now();
    let mut timings = PhaseTimings::new();
    let command_name = command_label(&cli.command);

    let start_dir = match resolve_start_dir(cli) {
        Ok(dir) => dir,
        Err(err) => {
            let fmt = cli.format.map_or(OutputFormat::Human, Into::into);
            render::emit_error(command_name, "direct", &err, fmt, &timings, cli.timing);
            return err.exit_code();
        }
    };

    let discover_start = Instant::now();
    let repo_ctx = discover_repo(&start_dir).ok();
    timings.record("repo_discover", discover_start.elapsed());

    let cfg_start = Instant::now();
    let overrides = cli.to_config_overrides();
    let resolved = match Config::load(repo_ctx.as_ref().map(|c| c.repo_root.as_path()), &overrides)
    {
        Ok(r) => r,
        Err(err) => {
            let fmt = cli.format.map_or(OutputFormat::Human, Into::into);
            render::emit_error(command_name, "direct", &err, fmt, &timings, cli.timing);
            return err.exit_code();
        }
    };
    timings.record("config_load", cfg_start.elapsed());

    logging::init_logging(resolved.config.observability.verbosity);
    trace_compiled_optional_crates();

    tracing::debug!(
        command = command_name,
        format = %resolved.config.observability.format,
        max_output_bytes = resolved.config.limits.max_output_bytes,
        "resolved configuration and initialized logging"
    );

    let format = resolved.config.observability.format;
    let budget = cli.effective_budget(&resolved.config);

    match &cli.command {
        Commands::Init => handle_init(
            &start_dir,
            command_name,
            &resolved.config,
            format,
            budget,
            &mut timings,
            total_start,
        ),
        Commands::Doctor { config, fix } => handle_doctor(
            &start_dir,
            repo_ctx.as_ref(),
            command_name,
            &resolved,
            DoctorOptions {
                include_config: *config,
                apply_fix: *fix,
            },
            format,
            budget,
            &mut timings,
            total_start,
        ),
        _ => {
            let Some(ctx) = repo_ctx else {
                let err = AgError::NotAGitRepo {
                    path: start_dir.display().to_string(),
                };
                timings.record("total", total_start.elapsed());
                render::emit_error(
                    command_name,
                    "direct",
                    &err,
                    format,
                    &timings,
                    resolved.config.observability.timing,
                );
                return err.exit_code();
            };
            dispatch_backend_command(
                &cli.command,
                command_name,
                ctx,
                &resolved.config,
                format,
                budget,
                &mut timings,
                total_start,
            )
        }
    }
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn dispatch_backend_command(
    command: &Commands,
    command_name: &str,
    repo_ctx: RepoContext,
    config: &Config,
    format: OutputFormat,
    budget: OutputBudget,
    timings: &mut PhaseTimings,
    total_start: Instant,
) -> ExitCode {
    let db_path = repo_ctx.db_path.clone();
    let backend = match Backend::select(repo_ctx, config.clone()) {
        Ok(b) => b,
        Err(err) => {
            timings.record("total", total_start.elapsed());
            render::emit_error(
                command_name,
                "direct",
                &err,
                format,
                timings,
                config.observability.timing,
            );
            return err.exit_code();
        }
    };
    let backend_name = backend.name();
    let cmd_start = Instant::now();

    match command {
        Commands::Session { action } => match action {
            SessionCommand::Start {
                agent,
                intent,
                model,
                base,
            } => finish_result(
                backend.session_start(SessionStartRequest {
                    agent_id: agent.clone(),
                    intent: intent.clone(),
                    model_name: model.clone(),
                    base_ref: base.clone(),
                }),
                render::format_session_start_human,
                command_name,
                backend_name,
                config,
                &db_path,
                format,
                budget,
                timings,
                cmd_start,
                total_start,
            ),
            SessionCommand::List { all } => finish_result(
                backend.session_list(*all),
                |sessions| render::format_session_list_human(sessions),
                command_name,
                backend_name,
                config,
                &db_path,
                format,
                budget,
                timings,
                cmd_start,
                total_start,
            ),
            SessionCommand::Discard { session_id } => finish_result(
                backend.session_discard(session_id),
                render::format_session_discard_human,
                command_name,
                backend_name,
                config,
                &db_path,
                format,
                budget,
                timings,
                cmd_start,
                total_start,
            ),
        },
        Commands::Checkpoint { action } => match action {
            CheckpointCommand::Create { session_id, intent } => finish_result(
                backend.checkpoint_create(CheckpointCreateRequest {
                    session_id: session_id.clone(),
                    intent_note: intent.clone(),
                }),
                render::format_checkpoint_human,
                command_name,
                backend_name,
                config,
                &db_path,
                format,
                budget,
                timings,
                cmd_start,
                total_start,
            ),
            CheckpointCommand::List { session_id } => finish_result(
                backend.checkpoint_list(session_id),
                |ckpts| render::format_checkpoint_list_human(ckpts),
                command_name,
                backend_name,
                config,
                &db_path,
                format,
                budget,
                timings,
                cmd_start,
                total_start,
            ),
            CheckpointCommand::Rollback {
                session_id,
                seq,
                checkpoint,
                to_base,
            } => finish_result(
                backend.checkpoint_rollback(CheckpointRollbackRequest {
                    session_id: session_id.clone(),
                    seq: *seq,
                    checkpoint_id: checkpoint.clone(),
                    to_base: *to_base,
                }),
                render::format_rollback_human,
                command_name,
                backend_name,
                config,
                &db_path,
                format,
                budget,
                timings,
                cmd_start,
                total_start,
            ),
        },
        Commands::Verify {
            session_id,
            checkpoint,
            full_log,
        } => match backend.verify_run(VerifyRunRequest {
            session_id: session_id.clone(),
            checkpoint_id: checkpoint.clone(),
            full_log: *full_log,
        }) {
            Ok(report) => {
                timings.record("verify", cmd_start.elapsed());
                timings.record("total", total_start.elapsed());
                let store = open_optional_store(&db_path, config);
                let human = render::format_verify_human(&report);
                let render_ctx = RenderContext {
                    command: command_name,
                    backend: backend_name,
                    format,
                    budget,
                    config,
                    store: store.as_ref(),
                    timings,
                    pre_truncated: report.truncated,
                    pre_full_ref: report.full_ref.as_deref(),
                };
                if let Err(err) = render::emit_success(&render_ctx, &report, &human) {
                    render::emit_error(
                        command_name,
                        backend_name,
                        &err,
                        format,
                        timings,
                        config.observability.timing,
                    );
                    return err.exit_code();
                }
                if report.passed {
                    ExitCode::Ok
                } else {
                    ExitCode::VerifyFailed
                }
            }
            Err(err) => {
                timings.record("verify", cmd_start.elapsed());
                timings.record("total", total_start.elapsed());
                render::emit_error(
                    command_name,
                    backend_name,
                    &err,
                    format,
                    timings,
                    config.observability.timing,
                );
                err.exit_code()
            }
        },
        Commands::Promote {
            session_id,
            target_branch,
            message,
            skip_verify,
        } => finish_result(
            backend.promote(PromoteRequest {
                session_id: session_id.clone(),
                target_branch: target_branch.clone(),
                commit_message: message.clone(),
                skip_verify: *skip_verify,
            }),
            render::format_promote_human,
            command_name,
            backend_name,
            config,
            &db_path,
            format,
            budget,
            timings,
            cmd_start,
            total_start,
        ),
        Commands::Output {
            ref_id,
            offset,
            limit,
        } => finish_result(
            backend.output_read(ref_id, *offset, *limit),
            render::format_output_slice_human,
            command_name,
            backend_name,
            config,
            &db_path,
            format,
            budget,
            timings,
            cmd_start,
            total_start,
        ),
        Commands::Init | Commands::Doctor { .. } => ExitCode::GeneralError,
    }
}

#[allow(clippy::too_many_arguments)]
fn finish_result<T, F>(
    res: ag_types::AgResult<T>,
    to_human: F,
    command_name: &str,
    backend_name: &str,
    config: &Config,
    db_path: &Path,
    format: OutputFormat,
    budget: OutputBudget,
    timings: &mut PhaseTimings,
    cmd_start: Instant,
    total_start: Instant,
) -> ExitCode
where
    T: Serialize,
    F: FnOnce(&T) -> String,
{
    timings.record(command_name, cmd_start.elapsed());
    timings.record("total", total_start.elapsed());
    match res {
        Ok(data) => {
            let store = open_optional_store(db_path, config);
            let human = to_human(&data);
            let render_ctx = RenderContext {
                command: command_name,
                backend: backend_name,
                format,
                budget,
                config,
                store: store.as_ref(),
                timings,
                pre_truncated: false,
                pre_full_ref: None,
            };
            if let Err(err) = render::emit_success(&render_ctx, &data, &human) {
                render::emit_error(
                    command_name,
                    backend_name,
                    &err,
                    format,
                    timings,
                    config.observability.timing,
                );
                return err.exit_code();
            }
            ExitCode::Ok
        }
        Err(err) => {
            render::emit_error(
                command_name,
                backend_name,
                &err,
                format,
                timings,
                config.observability.timing,
            );
            err.exit_code()
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_init(
    start_dir: &Path,
    command_name: &str,
    config: &Config,
    format: OutputFormat,
    budget: OutputBudget,
    timings: &mut PhaseTimings,
    total_start: Instant,
) -> ExitCode {
    let cmd_start = Instant::now();
    match init_repo(start_dir, config) {
        Ok(report) => {
            timings.record("init", cmd_start.elapsed());
            timings.record("total", total_start.elapsed());

            let store = open_optional_store(Path::new(&report.db_path), config);
            let human = render::format_init_human(&report);
            let render_ctx = RenderContext {
                command: command_name,
                backend: "direct",
                format,
                budget,
                config,
                store: store.as_ref(),
                timings,
                pre_truncated: false,
                pre_full_ref: None,
            };

            if let Err(err) = render::emit_success(&render_ctx, &report, &human) {
                render::emit_error(
                    command_name,
                    "direct",
                    &err,
                    format,
                    timings,
                    config.observability.timing,
                );
                return err.exit_code();
            }
            ExitCode::Ok
        }
        Err(err) => {
            timings.record("init", cmd_start.elapsed());
            timings.record("total", total_start.elapsed());
            render::emit_error(
                command_name,
                "direct",
                &err,
                format,
                timings,
                config.observability.timing,
            );
            err.exit_code()
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_doctor(
    start_dir: &Path,
    repo_ctx: Option<&RepoContext>,
    command_name: &str,
    resolved: &ResolvedConfig,
    opts: DoctorOptions,
    format: OutputFormat,
    budget: OutputBudget,
    timings: &mut PhaseTimings,
    total_start: Instant,
) -> ExitCode {
    let cmd_start = Instant::now();
    match run_doctor(start_dir, resolved, compiled_features(), opts) {
        Ok(report) => {
            timings.record("doctor", cmd_start.elapsed());
            timings.record("total", total_start.elapsed());

            let store = repo_ctx
                .filter(|ctx| ctx.db_path.is_file())
                .and_then(|ctx| open_optional_store(&ctx.db_path, &resolved.config));
            let human = render::format_doctor_human(&report);
            let render_ctx = RenderContext {
                command: command_name,
                backend: "direct",
                format,
                budget,
                config: &resolved.config,
                store: store.as_ref(),
                timings,
                pre_truncated: false,
                pre_full_ref: None,
            };

            if let Err(err) = render::emit_success(&render_ctx, &report, &human) {
                render::emit_error(
                    command_name,
                    "direct",
                    &err,
                    format,
                    timings,
                    resolved.config.observability.timing,
                );
                return err.exit_code();
            }
            ExitCode::Ok
        }
        Err(err) => {
            timings.record("doctor", cmd_start.elapsed());
            timings.record("total", total_start.elapsed());
            render::emit_error(
                command_name,
                "direct",
                &err,
                format,
                timings,
                resolved.config.observability.timing,
            );
            err.exit_code()
        }
    }
}

const fn command_label(command: &Commands) -> &'static str {
    match command {
        Commands::Init => "init",
        Commands::Doctor { config: true, .. } => "doctor.config",
        Commands::Doctor { config: false, .. } => "doctor.run",
        Commands::Session { action } => match action {
            SessionCommand::Start { .. } => "session.start",
            SessionCommand::List { .. } => "session.list",
            SessionCommand::Discard { .. } => "session.discard",
        },
        Commands::Checkpoint { action } => match action {
            CheckpointCommand::Create { .. } => "checkpoint.create",
            CheckpointCommand::List { .. } => "checkpoint.list",
            CheckpointCommand::Rollback { .. } => "checkpoint.rollback",
        },
        Commands::Verify { .. } => "verify.run",
        Commands::Promote { .. } => "session.promote",
        Commands::Output { .. } => "output.read",
    }
}

fn open_optional_store(db_path: &Path, config: &Config) -> Option<Store> {
    if db_path.is_file() {
        Store::open(db_path, config.limits.sqlite_cache_kb).ok()
    } else {
        None
    }
}

fn resolve_start_dir(cli: &Cli) -> ag_types::AgResult<PathBuf> {
    match &cli.repo {
        Some(path) => Ok(path.clone()),
        None => std::env::current_dir().map_err(|err| AgError::io("reading current dir", err)),
    }
}

const fn compiled_features() -> CompileFeatures {
    ag_core::core_compile_features(cfg!(feature = "daemon"), cfg!(feature = "mcp"))
}

fn trace_compiled_optional_crates() {
    #[cfg(feature = "daemon")]
    tracing::trace!(
        subsystem = ag_daemon::daemon_subsystem_label(),
        "optional crate linked"
    );

    #[cfg(feature = "mcp")]
    tracing::trace!(
        subsystem = ag_mcp::mcp_subsystem_label(),
        tools = ag_mcp::MCP_TOOL_NAMES.len(),
        "optional crate linked"
    );
}
