//! @ag:role Entry point for the single all-in-one `ag` binary with pure sync fast-path and exit codes.
//! @ag:gotcha Never spin up a tokio runtime in the CLI fast-path and never print diagnostics to stdout.

mod cli;
mod logging;
mod render;

use ag_core::doctor::{run_doctor, DoctorOptions};
use ag_core::repo::{discover_repo, init_repo};
use ag_core::store::Store;
use ag_types::{AgError, CompileFeatures, Config, ExitCode, OutputFormat, PhaseTimings};
use clap::Parser;
use std::path::PathBuf;
use std::time::Instant;

use crate::cli::{Cli, Commands};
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

fn run(cli: &Cli) -> ExitCode {
    let total_start = Instant::now();
    let mut timings = PhaseTimings::new();
    let backend_name = "direct";
    let command_name = match &cli.command {
        Commands::Init => "init",
        Commands::Doctor { config: true, .. } => "doctor.config",
        Commands::Doctor { config: false, .. } => "doctor.run",
    };

    // Determine working directory
    let start_dir = match resolve_start_dir(cli) {
        Ok(dir) => dir,
        Err(err) => {
            let fmt = cli.format.map_or(OutputFormat::Human, Into::into);
            render::emit_error(command_name, backend_name, &err, fmt, &timings, cli.timing);
            return err.exit_code();
        }
    };

    // Best-effort repo discovery so Layer 3 (<repo>/.ag/config.toml) is loaded when inside a Git repo.
    let discover_start = Instant::now();
    let repo_ctx = discover_repo(&start_dir).ok();
    timings.record("repo_discover", discover_start.elapsed());

    // Resolve 5-layer configuration
    let cfg_start = Instant::now();
    let overrides = cli.to_config_overrides();
    let resolved = match Config::load(repo_ctx.as_ref().map(|c| c.repo_root.as_path()), &overrides)
    {
        Ok(r) => r,
        Err(err) => {
            let fmt = cli.format.map_or(OutputFormat::Human, Into::into);
            render::emit_error(command_name, backend_name, &err, fmt, &timings, cli.timing);
            return err.exit_code();
        }
    };
    timings.record("config_load", cfg_start.elapsed());

    // Initialize stderr-only logging before emitting any tracing events
    logging::init_logging(resolved.config.observability.verbosity);
    trace_compiled_optional_crates();

    tracing::debug!(
        command = command_name,
        backend = backend_name,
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
            backend_name,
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
            backend_name,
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
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_init(
    start_dir: &std::path::Path,
    command_name: &str,
    backend_name: &str,
    config: &Config,
    format: OutputFormat,
    budget: ag_types::OutputBudget,
    timings: &mut PhaseTimings,
    total_start: Instant,
) -> ExitCode {
    let cmd_start = Instant::now();
    match init_repo(start_dir, config) {
        Ok(report) => {
            timings.record("init", cmd_start.elapsed());
            timings.record("total", total_start.elapsed());

            let store = Store::open(
                std::path::Path::new(&report.db_path),
                config.limits.sqlite_cache_kb,
            )
            .ok();
            let human = render::format_init_human(&report);
            let render_ctx = RenderContext {
                command: command_name,
                backend: backend_name,
                format,
                budget,
                config,
                store: store.as_ref(),
                timings,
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
            ExitCode::Ok
        }
        Err(err) => {
            timings.record("init", cmd_start.elapsed());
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
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_doctor(
    start_dir: &std::path::Path,
    repo_ctx: Option<&ag_core::repo::RepoContext>,
    command_name: &str,
    backend_name: &str,
    resolved: &ag_types::ResolvedConfig,
    opts: DoctorOptions,
    format: OutputFormat,
    budget: ag_types::OutputBudget,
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
                .and_then(|ctx| {
                    Store::open(&ctx.db_path, resolved.config.limits.sqlite_cache_kb).ok()
                });
            let human = render::format_doctor_human(&report);
            let render_ctx = RenderContext {
                command: command_name,
                backend: backend_name,
                format,
                budget,
                config: &resolved.config,
                store: store.as_ref(),
                timings,
            };

            if let Err(err) = render::emit_success(&render_ctx, &report, &human) {
                render::emit_error(
                    command_name,
                    backend_name,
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
                backend_name,
                &err,
                format,
                timings,
                resolved.config.observability.timing,
            );
            err.exit_code()
        }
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
