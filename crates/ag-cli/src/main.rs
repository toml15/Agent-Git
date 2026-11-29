//! @ag:role Entry point for the single all-in-one `ag` binary with pure sync fast-path, dual-mode daemon dispatch, telemetry, and trace export.
//! @ag:gotcha Never spin up a tokio runtime in normal CLI client commands; only `__daemon-internal` initializes `tokio`.

mod backend;
mod cli;
mod logging;
mod render;

use ag_core::doctor::{run_doctor, DoctorOptions};
use ag_core::repo::{discover_repo, init_repo, RepoContext};
use ag_core::store::Store;
use ag_core::CoordBackend;
use ag_types::{
    AgError, BusPollRequest, BusPublishRequest, CheckpointCreateRequest, CheckpointRollbackRequest,
    CompileFeatures, Config, DiffRequest, ExitCode, LeaseClaimRequest, MapOptions, MetricRecord,
    OutputBudget, OutputFormat, PhaseTimings, PromoteRequest, ResolvedConfig, SessionStartRequest,
    TicketOpenRequest, TicketReplyRequest, VerifyRunRequest, WorkspaceSyncRequest,
};
use clap::Parser;
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::backend::Backend;
use crate::cli::{
    BusCommand, CheckpointCommand, Cli, Commands, DaemonCommand, LeaseCommand, McpCommand,
    SessionCommand, TicketCommand,
};
use crate::render::{EmitStats, RenderContext};

fn main() -> std::process::ExitCode {
    let cli = match Cli::try_parse() {
        Ok(parsed) => parsed,
        Err(err) => {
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

    let trace_guard = logging::init_logging(
        resolved.config.observability.verbosity,
        cli.trace_out.as_deref(),
        resolved.config.observability.trace_export,
    );
    trace_compiled_optional_crates();

    tracing::debug!(
        command = command_name,
        format = %resolved.config.observability.format,
        max_output_bytes = resolved.config.limits.max_output_bytes,
        "resolved configuration and initialized logging"
    );

    let format = resolved.config.observability.format;
    let budget = cli.effective_budget(&resolved.config);

    let exit_code = match &cli.command {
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
        Commands::Daemon { action } => {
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
                trace_guard.flush();
                return err.exit_code();
            };
            handle_daemon_command(
                action,
                command_name,
                &ctx,
                &resolved.config,
                format,
                budget,
                &mut timings,
                total_start,
            )
        }
        Commands::DaemonInternal => {
            let Some(ctx) = repo_ctx else {
                trace_guard.flush();
                return ExitCode::RepoNotInitialized;
            };
            handle_daemon_internal(ctx, resolved.config)
        }
        Commands::Mcp { action } => handle_mcp_command(
            action,
            command_name,
            &start_dir,
            repo_ctx,
            &resolved.config,
            format,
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
                trace_guard.flush();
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
    };

    trace_guard.flush();
    exit_code
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn handle_daemon_command(
    action: &DaemonCommand,
    command_name: &str,
    ctx: &RepoContext,
    config: &Config,
    format: OutputFormat,
    budget: OutputBudget,
    timings: &mut PhaseTimings,
    total_start: Instant,
) -> ExitCode {
    #[cfg(not(feature = "daemon"))]
    {
        let _ = (action, ctx, budget);
        let err = AgError::feature_disabled(
            "daemon",
            ag_types::DisabledReason::CompileTime,
            "Rebuild `ag` with Cargo feature `daemon` enabled.",
        );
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

    #[cfg(feature = "daemon")]
    {
        let cmd_start = Instant::now();
        let db_path = &ctx.db_path;
        let endpoint = ag_daemon::endpoint_for_repo(&ctx.ag_dir);

        match action {
            DaemonCommand::Start => {
                if !ctx.db_path.is_file() {
                    let err = AgError::RepoNotInitialized {
                        repo_root: ctx.repo_root.display().to_string(),
                    };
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
                if let Some(client) = ag_daemon::DaemonBackend::probe(
                    &ctx.ag_dir,
                    config.mode.socket_connect_timeout_ms,
                ) {
                    let status = client.ping().ok();
                    let report = ag_types::DaemonActionReport {
                        action: "start".to_string(),
                        running: true,
                        pid: status.and_then(|s| s.pid),
                        endpoint,
                        message: "daemon is already running".to_string(),
                    };
                    return finish_result(
                        Ok(report),
                        render::format_daemon_action_human,
                        command_name,
                        "daemon",
                        None,
                        config,
                        db_path,
                        format,
                        budget,
                        timings,
                        cmd_start,
                        total_start,
                    );
                }

                let _ = ag_daemon::cleanup_stale_files(&ctx.ag_dir);
                let start_res = crate::backend::spawn_detached_daemon(&ctx.repo_root)
                    .and_then(|()| crate::backend::wait_for_daemon_ready(&ctx.ag_dir, 4000))
                    .and_then(|client| client.ping())
                    .map(|status| ag_types::DaemonActionReport {
                        action: "start".to_string(),
                        running: status.running,
                        pid: status.pid,
                        endpoint: status.endpoint,
                        message: "daemon started".to_string(),
                    });

                finish_result(
                    start_res,
                    render::format_daemon_action_human,
                    command_name,
                    "daemon",
                    None,
                    config,
                    db_path,
                    format,
                    budget,
                    timings,
                    cmd_start,
                    total_start,
                )
            }
            DaemonCommand::Stop => {
                let stop_res = if let Some(client) = ag_daemon::DaemonBackend::probe(
                    &ctx.ag_dir,
                    config.mode.socket_connect_timeout_ms,
                ) {
                    let pid = client.ping().ok().and_then(|s| s.pid);
                    let _ = client.shutdown();
                    // Wait briefly until lock is released and socket removed
                    let deadline = Instant::now() + Duration::from_millis(1500);
                    while Instant::now() < deadline && ag_daemon::is_lock_held(&ctx.ag_dir) {
                        std::thread::sleep(Duration::from_millis(15));
                    }
                    let _ = ag_daemon::cleanup_stale_files(&ctx.ag_dir);
                    Ok(ag_types::DaemonActionReport {
                        action: "stop".to_string(),
                        running: false,
                        pid,
                        endpoint,
                        message: "daemon stopped".to_string(),
                    })
                } else {
                    let _ = ag_daemon::cleanup_stale_files(&ctx.ag_dir);
                    Ok(ag_types::DaemonActionReport {
                        action: "stop".to_string(),
                        running: false,
                        pid: None,
                        endpoint,
                        message: "daemon was not running".to_string(),
                    })
                };

                finish_result(
                    stop_res,
                    render::format_daemon_action_human,
                    command_name,
                    "direct",
                    None,
                    config,
                    db_path,
                    format,
                    budget,
                    timings,
                    cmd_start,
                    total_start,
                )
            }
            DaemonCommand::Status => {
                let status = if let Some(client) = ag_daemon::DaemonBackend::probe(
                    &ctx.ag_dir,
                    config.mode.socket_connect_timeout_ms,
                ) {
                    client
                        .ping()
                        .unwrap_or_else(|_| ag_types::DaemonStatusReport {
                            running: false,
                            pid: None,
                            endpoint: endpoint.clone(),
                            uptime_s: None,
                            connected_clients: None,
                            shadow_merge_enabled: false,
                            idle_timeout_s: config.mode.daemon_idle_timeout_s,
                        })
                } else {
                    ag_types::DaemonStatusReport {
                        running: false,
                        pid: ag_daemon::read_pid_info(&ctx.ag_dir)
                            .filter(|_| ag_daemon::is_lock_held(&ctx.ag_dir))
                            .map(|p| p.pid),
                        endpoint,
                        uptime_s: None,
                        connected_clients: None,
                        shadow_merge_enabled: cfg!(feature = "shadow-merge")
                            && config.features.shadow_merge,
                        idle_timeout_s: config.mode.daemon_idle_timeout_s,
                    }
                };

                let backend_label = if status.running { "daemon" } else { "direct" };
                finish_result(
                    Ok(status),
                    render::format_daemon_status_human,
                    command_name,
                    backend_label,
                    None,
                    config,
                    db_path,
                    format,
                    budget,
                    timings,
                    cmd_start,
                    total_start,
                )
            }
        }
    }
}

fn handle_daemon_internal(ctx: RepoContext, config: Config) -> ExitCode {
    #[cfg(feature = "daemon")]
    {
        match ag_daemon::run_daemon_server(ctx, config) {
            Ok(()) => ExitCode::Ok,
            Err(err) => err.exit_code(),
        }
    }
    #[cfg(not(feature = "daemon"))]
    {
        let _ = (ctx, config);
        ExitCode::FeatureDisabled
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_mcp_command(
    action: &McpCommand,
    command_name: &str,
    start_dir: &Path,
    repo_ctx: Option<RepoContext>,
    config: &Config,
    format: OutputFormat,
    timings: &mut PhaseTimings,
    total_start: Instant,
) -> ExitCode {
    match action {
        McpCommand::Serve => {
            #[cfg(not(feature = "mcp"))]
            {
                let _ = (start_dir, repo_ctx);
                let err = AgError::feature_disabled(
                    "mcp",
                    ag_types::DisabledReason::CompileTime,
                    "Rebuild `ag` with Cargo feature `mcp` enabled.",
                );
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

            #[cfg(feature = "mcp")]
            {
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
                        timings,
                        config.observability.timing,
                    );
                    return err.exit_code();
                };

                let db_path = ctx.db_path.clone();
                let backend = match Backend::select(ctx, config.clone()) {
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

                let db_opt = db_path.is_file().then_some(db_path.as_path());
                match ag_mcp::serve_stdio(&backend, config, db_opt) {
                    Ok(()) => ExitCode::Ok,
                    Err(err) => {
                        tracing::error!(error = %err, "MCP stdio server failed");
                        err.exit_code()
                    }
                }
            }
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
    let session_hint = command_session_id(command);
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
                session_hint,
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
                session_hint,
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
                session_hint,
                config,
                &db_path,
                format,
                budget,
                timings,
                cmd_start,
                total_start,
            ),
            SessionCommand::Sync {
                session_id,
                peer_checkpoint_ref,
            } => finish_result(
                backend.workspace_sync(WorkspaceSyncRequest {
                    session_id: session_id.clone(),
                    peer_checkpoint_ref: peer_checkpoint_ref.clone(),
                }),
                render::format_workspace_sync_human,
                command_name,
                backend_name,
                session_hint,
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
                session_hint,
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
                session_hint,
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
                session_hint,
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
                match render::emit_success(&render_ctx, &report, &human) {
                    Ok(stats) => {
                        let exit = if report.passed {
                            ExitCode::Ok
                        } else {
                            ExitCode::VerifyFailed
                        };
                        maybe_record_metric(
                            store.as_ref(),
                            config,
                            command_name,
                            backend_name,
                            session_hint,
                            total_start.elapsed(),
                            exit,
                            stats,
                        );
                        exit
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
            session_hint,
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
            session_hint,
            config,
            &db_path,
            format,
            budget,
            timings,
            cmd_start,
            total_start,
        ),
        Commands::Map {
            write,
            check,
            no_leases,
        } => match backend.repo_map(MapOptions {
            write: *write,
            check: *check,
            include_leases: !*no_leases,
        }) {
            Ok(report) => {
                timings.record("repo_map", cmd_start.elapsed());
                timings.record("total", total_start.elapsed());
                let store = open_optional_store(&db_path, config);
                let human = render::format_map_human(&report);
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
                match render::emit_success(&render_ctx, &report, &human) {
                    Ok(stats) => {
                        let check_failed = *check
                            && (report.drift_detected
                                || (config.repo_map.require_annotations
                                    && !report.missing_annotations.is_empty()));
                        let exit = if check_failed {
                            ExitCode::VerifyFailed
                        } else {
                            ExitCode::Ok
                        };
                        maybe_record_metric(
                            store.as_ref(),
                            config,
                            command_name,
                            backend_name,
                            None,
                            total_start.elapsed(),
                            exit,
                            stats,
                        );
                        exit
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
            Err(err) => {
                timings.record("repo_map", cmd_start.elapsed());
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
        Commands::Diff {
            session_id,
            summary,
        } => finish_result(
            backend.diff_session(DiffRequest {
                session_id: session_id.clone(),
                summary_only: *summary,
            }),
            render::format_diff_human,
            command_name,
            backend_name,
            session_hint,
            config,
            &db_path,
            format,
            budget,
            timings,
            cmd_start,
            total_start,
        ),
        Commands::Lease { action } => match action {
            LeaseCommand::Claim {
                session,
                files,
                symbols,
                intent,
                ttl,
                strict,
            } => finish_result(
                backend.lease_claim(LeaseClaimRequest {
                    session_id: session.clone(),
                    files: files.clone(),
                    symbols: symbols.clone(),
                    intent: intent.clone(),
                    ttl_s: *ttl,
                    strict: *strict,
                }),
                render::format_lease_claim_human,
                command_name,
                backend_name,
                session_hint,
                config,
                &db_path,
                format,
                budget,
                timings,
                cmd_start,
                total_start,
            ),
            LeaseCommand::Release { session, files } => finish_result(
                backend.lease_release(session, files),
                render::format_lease_release_human,
                command_name,
                backend_name,
                session_hint,
                config,
                &db_path,
                format,
                budget,
                timings,
                cmd_start,
                total_start,
            ),
            LeaseCommand::List { file } => finish_result(
                backend.lease_list(file.as_deref()),
                |leases| render::format_lease_list_human(leases),
                command_name,
                backend_name,
                session_hint,
                config,
                &db_path,
                format,
                budget,
                timings,
                cmd_start,
                total_start,
            ),
        },
        Commands::Bus { action } => match action {
            BusCommand::Publish {
                session,
                topic,
                payload,
                checkpoint_ref,
            } => finish_result(
                backend.bus_publish(BusPublishRequest {
                    session_id: session.clone(),
                    topic: topic.clone(),
                    payload_json: payload.clone(),
                    checkpoint_ref: checkpoint_ref.clone(),
                }),
                render::format_bus_publish_human,
                command_name,
                backend_name,
                session_hint,
                config,
                &db_path,
                format,
                budget,
                timings,
                cmd_start,
                total_start,
            ),
            BusCommand::Poll {
                since,
                topics,
                limit,
                follow,
                max_events,
            } => {
                if *follow {
                    return handle_bus_follow(
                        &backend,
                        *since,
                        topics,
                        *max_events,
                        format,
                        config,
                        timings,
                    );
                }
                finish_result(
                    backend.bus_poll(BusPollRequest {
                        since_seq: *since,
                        topics: topics.clone(),
                        limit: *limit,
                    }),
                    render::format_bus_poll_human,
                    command_name,
                    backend_name,
                    session_hint,
                    config,
                    &db_path,
                    format,
                    budget,
                    timings,
                    cmd_start,
                    total_start,
                )
            }
        },
        Commands::Ticket { action } => match action {
            TicketCommand::Open {
                file,
                session_a,
                session_b,
                message,
                max_rounds,
            } => finish_result(
                backend.ticket_open(TicketOpenRequest {
                    file_path: file.clone(),
                    session_a: session_a.clone(),
                    session_b: session_b.clone(),
                    message: message.clone(),
                    max_rounds: *max_rounds,
                }),
                render::format_ticket_human,
                command_name,
                backend_name,
                session_hint,
                config,
                &db_path,
                format,
                budget,
                timings,
                cmd_start,
                total_start,
            ),
            TicketCommand::Reply {
                ticket_id,
                session,
                message,
            } => finish_result(
                backend.ticket_reply(TicketReplyRequest {
                    ticket_id: ticket_id.clone(),
                    sender_session: session.clone(),
                    message: message.clone(),
                }),
                render::format_ticket_human,
                command_name,
                backend_name,
                session_hint,
                config,
                &db_path,
                format,
                budget,
                timings,
                cmd_start,
                total_start,
            ),
            TicketCommand::Resolve { ticket_id, note } => finish_result(
                backend.ticket_resolve(ticket_id, note.as_deref()),
                render::format_ticket_human,
                command_name,
                backend_name,
                session_hint,
                config,
                &db_path,
                format,
                budget,
                timings,
                cmd_start,
                total_start,
            ),
            TicketCommand::List { status } => finish_result(
                backend.ticket_list(status.map(Into::into)),
                |tickets| render::format_ticket_list_human(tickets),
                command_name,
                backend_name,
                session_hint,
                config,
                &db_path,
                format,
                budget,
                timings,
                cmd_start,
                total_start,
            ),
        },
        Commands::Stats { since } => {
            #[cfg(feature = "analyze")]
            let since_res = ag_core::analytics::parse_duration_secs(since);
            #[cfg(not(feature = "analyze"))]
            let since_res: ag_types::AgResult<u64> = {
                let _ = since;
                Ok(7 * 86_400)
            };

            match since_res {
                Ok(since_s) => finish_result(
                    backend.stats(since_s),
                    render::format_stats_human,
                    command_name,
                    backend_name,
                    None,
                    config,
                    &db_path,
                    format,
                    budget,
                    timings,
                    cmd_start,
                    total_start,
                ),
                Err(err) => {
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
        Commands::Analyze { session_id } => finish_result(
            backend.analyze(session_id.as_deref()),
            render::format_analyze_human,
            command_name,
            backend_name,
            session_id.as_deref(),
            config,
            &db_path,
            format,
            budget,
            timings,
            cmd_start,
            total_start,
        ),
        Commands::CheckConflicts { session } => finish_result(
            backend.check_conflicts(session.as_deref()),
            render::format_shadow_merge_human,
            command_name,
            backend_name,
            session.as_deref(),
            config,
            &db_path,
            format,
            budget,
            timings,
            cmd_start,
            total_start,
        ),
        Commands::Init
        | Commands::Doctor { .. }
        | Commands::Daemon { .. }
        | Commands::DaemonInternal
        | Commands::Mcp { .. } => ExitCode::GeneralError,
    }
}

fn handle_bus_follow(
    backend: &Backend,
    since_seq: i64,
    topics: &[String],
    max_events: usize,
    format: OutputFormat,
    config: &Config,
    timings: &PhaseTimings,
) -> ExitCode {
    let stream_fmt = match format {
        OutputFormat::Human => OutputFormat::Human,
        OutputFormat::Json | OutputFormat::Jsonl | OutputFormat::Compact => OutputFormat::Jsonl,
    };

    match backend {
        #[cfg(feature = "daemon")]
        Backend::Daemon(client) => {
            match client.follow_bus(since_seq, topics, max_events, |ev| {
                render::emit_stream_event(&ev, stream_fmt)?;
                Ok(true)
            }) {
                Ok(()) => ExitCode::Ok,
                Err(err) => {
                    render::emit_error(
                        "bus.poll",
                        "daemon",
                        &err,
                        format,
                        timings,
                        config.observability.timing,
                    );
                    err.exit_code()
                }
            }
        }
        Backend::Direct(direct) => {
            // Graceful pull-based fallback when no daemon is running
            let mut cursor = since_seq;
            let mut emitted = 0usize;
            loop {
                match direct.bus_poll(BusPollRequest {
                    since_seq: cursor,
                    topics: topics.to_vec(),
                    limit: 50,
                }) {
                    Ok(poll) => {
                        for ev in poll.events {
                            cursor = cursor.max(ev.seq);
                            if let Err(err) = render::emit_stream_event(&ev, stream_fmt) {
                                render::emit_error(
                                    "bus.poll",
                                    "direct",
                                    &err,
                                    format,
                                    timings,
                                    config.observability.timing,
                                );
                                return err.exit_code();
                            }
                            emitted += 1;
                            if max_events > 0 && emitted >= max_events {
                                return ExitCode::Ok;
                            }
                        }
                        std::thread::sleep(Duration::from_millis(80));
                    }
                    Err(err) => {
                        render::emit_error(
                            "bus.poll",
                            "direct",
                            &err,
                            format,
                            timings,
                            config.observability.timing,
                        );
                        return err.exit_code();
                    }
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn finish_result<T, F>(
    res: ag_types::AgResult<T>,
    to_human: F,
    command_name: &str,
    backend_name: &str,
    session_id: Option<&str>,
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
            match render::emit_success(&render_ctx, &data, &human) {
                Ok(stats) => {
                    maybe_record_metric(
                        store.as_ref(),
                        config,
                        command_name,
                        backend_name,
                        session_id,
                        total_start.elapsed(),
                        ExitCode::Ok,
                        stats,
                    );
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
        Err(err) => {
            let store = open_optional_store(db_path, config);
            maybe_record_metric(
                store.as_ref(),
                config,
                command_name,
                backend_name,
                session_id,
                total_start.elapsed(),
                err.exit_code(),
                EmitStats::default(),
            );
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
fn maybe_record_metric(
    store: Option<&Store>,
    config: &Config,
    command: &str,
    backend: &str,
    session_id: Option<&str>,
    elapsed: Duration,
    exit_code: ExitCode,
    stats: EmitStats,
) {
    if !config.features.metrics_collection {
        tracing::trace!(
            feature = "metrics_collection",
            "skipped disabled metric insert"
        );
        return;
    }
    let Some(db) = store else {
        return;
    };
    let duration_us = u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX);
    let extra_json = stats.truncated.then(|| "{\"truncated\":true}".to_string());
    let rec = MetricRecord {
        command: command.to_string(),
        backend: backend.to_string(),
        session_id: session_id.map(ToOwned::to_owned),
        duration_us,
        exit_code: i32::from(exit_code.code()),
        output_bytes: stats.output_bytes,
        raw_est_bytes: stats.raw_est_bytes,
        extra_json,
    };
    let _ = db.record_metric(&rec);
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

            match render::emit_success(&render_ctx, &report, &human) {
                Ok(stats) => {
                    maybe_record_metric(
                        store.as_ref(),
                        config,
                        command_name,
                        "direct",
                        None,
                        total_start.elapsed(),
                        ExitCode::Ok,
                        stats,
                    );
                    ExitCode::Ok
                }
                Err(err) => {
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
        Ok(mut report) => {
            // Enrich daemon check with live IPC responsiveness when compiled with `daemon`
            #[cfg(feature = "daemon")]
            if let Some(ctx) = repo_ctx {
                if let Some(client) = ag_daemon::DaemonBackend::probe(
                    &ctx.ag_dir,
                    resolved.config.mode.socket_connect_timeout_ms,
                ) {
                    if let Ok(status) = client.ping() {
                        if let Some(check) = report.checks.iter_mut().find(|c| c.name == "daemon") {
                            check.status = ag_types::CheckStatus::Ok;
                            check.message = format!(
                                "Daemon responsive (pid={}, uptime={}s, clients={}, endpoint={})",
                                status.pid.unwrap_or(0),
                                status.uptime_s.unwrap_or(0),
                                status.connected_clients.unwrap_or(0),
                                status.endpoint
                            );
                            check.hint = None;
                        }
                    }
                }
            }
            #[cfg(not(feature = "daemon"))]
            let _ = &mut report;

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

            match render::emit_success(&render_ctx, &report, &human) {
                Ok(stats) => {
                    maybe_record_metric(
                        store.as_ref(),
                        &resolved.config,
                        command_name,
                        "direct",
                        None,
                        total_start.elapsed(),
                        ExitCode::Ok,
                        stats,
                    );
                    ExitCode::Ok
                }
                Err(err) => {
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

fn command_session_id(command: &Commands) -> Option<&str> {
    match command {
        Commands::Session {
            action: SessionCommand::Discard { session_id } | SessionCommand::Sync { session_id, .. },
        }
        | Commands::Checkpoint {
            action:
                CheckpointCommand::Create { session_id, .. }
                | CheckpointCommand::List { session_id }
                | CheckpointCommand::Rollback { session_id, .. },
        }
        | Commands::Verify { session_id, .. }
        | Commands::Promote { session_id, .. }
        | Commands::Diff { session_id, .. } => Some(session_id.as_str()),
        Commands::Lease {
            action: LeaseCommand::Claim { session, .. } | LeaseCommand::Release { session, .. },
        }
        | Commands::Bus {
            action: BusCommand::Publish { session, .. },
        }
        | Commands::Ticket {
            action: TicketCommand::Reply { session, .. },
        } => Some(session.as_str()),
        Commands::Ticket {
            action: TicketCommand::Open { session_a, .. },
        } => Some(session_a.as_str()),
        Commands::Analyze { session_id }
        | Commands::CheckConflicts {
            session: session_id,
        } => session_id.as_deref(),
        _ => None,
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
            SessionCommand::Sync { .. } => "workspace.sync",
        },
        Commands::Checkpoint { action } => match action {
            CheckpointCommand::Create { .. } => "checkpoint.create",
            CheckpointCommand::List { .. } => "checkpoint.list",
            CheckpointCommand::Rollback { .. } => "checkpoint.rollback",
        },
        Commands::Verify { .. } => "verify.run",
        Commands::Promote { .. } => "session.promote",
        Commands::Output { .. } => "output.read",
        Commands::Map { .. } => "repo.map",
        Commands::Diff { .. } => "diff.summary",
        Commands::Lease { action } => match action {
            LeaseCommand::Claim { .. } => "lease.claim",
            LeaseCommand::Release { .. } => "lease.release",
            LeaseCommand::List { .. } => "lease.list",
        },
        Commands::Bus { action } => match action {
            BusCommand::Publish { .. } => "bus.publish",
            BusCommand::Poll { .. } => "bus.poll",
        },
        Commands::Ticket { action } => match action {
            TicketCommand::Open { .. } => "ticket.open",
            TicketCommand::Reply { .. } => "ticket.reply",
            TicketCommand::Resolve { .. } => "ticket.resolve",
            TicketCommand::List { .. } => "ticket.list",
        },
        Commands::Stats { .. } => "stats",
        Commands::Analyze { .. } => "analyze",
        Commands::CheckConflicts { .. } => "shadow.check",
        Commands::Daemon { action } => match action {
            DaemonCommand::Start => "daemon.start",
            DaemonCommand::Stop => "daemon.stop",
            DaemonCommand::Status => "daemon.status",
        },
        Commands::DaemonInternal => "daemon.serve",
        Commands::Mcp { action } => match action {
            McpCommand::Serve => "mcp.serve",
        },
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
