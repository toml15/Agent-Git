//! @ag:role Static enum dispatch selecting `DirectBackend` or synchronous `DaemonBackend` with auto-detect and auto-spawn.
//! @ag:gotcha Never introduce `Box<dyn CoordBackend>` or initialize a `tokio` runtime on CLI client paths.

use ag_core::repo::RepoContext;
use ag_core::{CoordBackend, DirectBackend};
#[cfg(not(feature = "daemon"))]
use ag_types::DisabledReason;
use ag_types::{
    AgError, AgResult, AnalyzeReport, BackendMode, BusEvent, BusPollReport, BusPollRequest,
    BusPublishRequest, Checkpoint, CheckpointCreateRequest, CheckpointRollbackReport,
    CheckpointRollbackRequest, Config, ConflictTicket, DiffReport, DiffRequest, Lease,
    LeaseClaimReport, LeaseClaimRequest, LeaseReleaseReport, MapOptions, MapReport,
    OutputSliceReport, PromoteReport, PromoteRequest, Session, SessionDiscardReport,
    SessionStartReport, SessionStartRequest, ShadowMergeReport, StatsReport, TicketOpenRequest,
    TicketReplyRequest, TicketStatus, VerifyReport, VerifyRunRequest, WorkspaceSyncReport,
    WorkspaceSyncRequest,
};
#[cfg(feature = "daemon")]
use std::path::Path;
#[cfg(feature = "daemon")]
use std::process::{Command, Stdio};
#[cfg(feature = "daemon")]
use std::time::{Duration, Instant};

/// Static-dispatch coordination backend selected at CLI startup.
#[derive(Debug)]
#[allow(clippy::large_enum_variant)]
pub(crate) enum Backend {
    Direct(DirectBackend),
    #[cfg(feature = "daemon")]
    Daemon(ag_daemon::DaemonBackend),
}

impl Backend {
    /// Resolves and constructs the active backend according to `config.mode.backend` (`auto` | `standalone` | `daemon`).
    ///
    /// # Errors
    /// Returns [`AgError::DaemonUnavailable`] (`7`) or [`AgError::FeatureDisabled`] (`6`) if daemon mode is forced and unavailable.
    pub(crate) fn select(repo_ctx: RepoContext, config: Config) -> AgResult<Self> {
        match config.mode.backend {
            BackendMode::Standalone => Ok(Self::Direct(DirectBackend::new(repo_ctx, config))),
            BackendMode::Auto => {
                #[cfg(feature = "daemon")]
                {
                    if let Some(client) = ag_daemon::DaemonBackend::probe(
                        &repo_ctx.ag_dir,
                        config.mode.socket_connect_timeout_ms,
                    ) {
                        tracing::debug!("connected to running daemon in auto mode");
                        return Ok(Self::Daemon(client));
                    }
                    tracing::debug!("daemon not running; falling back to direct backend");
                }
                Ok(Self::Direct(DirectBackend::new(repo_ctx, config)))
            }
            BackendMode::Daemon => {
                #[cfg(feature = "daemon")]
                {
                    if let Ok(client) = ag_daemon::DaemonBackend::connect(
                        &repo_ctx.ag_dir,
                        config.mode.socket_connect_timeout_ms,
                    ) {
                        return Ok(Self::Daemon(client));
                    }
                    if config.mode.auto_spawn_daemon {
                        spawn_detached_daemon(&repo_ctx.repo_root)?;
                        let client = wait_for_daemon_ready(&repo_ctx.ag_dir, 1500)?;
                        return Ok(Self::Daemon(client));
                    }
                    Err(AgError::DaemonUnavailable {
                        message: "daemon backend required (`--daemon`), but no daemon is running (start with `ag daemon start` or set `mode.auto_spawn_daemon = true`)".to_string(),
                    })
                }
                #[cfg(not(feature = "daemon"))]
                {
                    Err(AgError::feature_disabled(
                        "daemon",
                        DisabledReason::CompileTime,
                        "Rebuild `ag` with Cargo feature `daemon` enabled.",
                    ))
                }
            }
        }
    }

    /// Canonical backend name reported in JSON envelopes and tracing spans.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Direct(_) => "direct",
            #[cfg(feature = "daemon")]
            Self::Daemon(_) => "daemon",
        }
    }
}

/// Spawns `ag -C <repo_root> __daemon-internal` detached without leaking parent stdout/stderr pipes.
///
/// # Errors
/// Returns [`AgError::Io`] if locating the current executable or spawning the child process fails.
#[cfg(feature = "daemon")]
pub(crate) fn spawn_detached_daemon(repo_root: &Path) -> AgResult<()> {
    let exe = std::env::current_exe().map_err(|err| AgError::io("locating ag executable", err))?;

    #[cfg(unix)]
    {
        Command::new(exe)
            .arg("-C")
            .arg(repo_root)
            .arg("__daemon-internal")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|err| AgError::io("spawning background ag daemon", err))?;
        Ok(())
    }

    #[cfg(windows)]
    {
        // Rust's `Command::spawn` passes `bInheritHandles = TRUE` on Windows, which leaks the caller's
        // stdout/stderr pipes into a detached child and causes piped callers (`Command::output`, Python
        // `subprocess.run(capture_output=True)`) to hang waiting for EOF. Launching via `Start-Process`
        // breaks handle inheritance cleanly with zero `unsafe` code.
        let exe_s = exe.display().to_string().replace('\'', "''");
        let repo_s = repo_root.display().to_string().replace('\'', "''");
        let ps_cmd = format!(
            "Start-Process -FilePath '{exe_s}' -ArgumentList @('-C','{repo_s}','__daemon-internal') -WindowStyle Hidden"
        );
        let status = Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-WindowStyle",
                "Hidden",
                "-Command",
                &ps_cmd,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|err| AgError::io("launching detached ag daemon via Start-Process", err))?;
        if !status.success() {
            return Err(AgError::DaemonUnavailable {
                message: format!("failed to launch detached daemon (launcher exit={status})"),
            });
        }
        Ok(())
    }
}

/// Polls until the newly spawned daemon responds to `daemon.ping`, up to `timeout_ms`.
///
/// # Errors
/// Returns [`AgError::DaemonUnavailable`] if the daemon fails to become ready in time.
#[cfg(feature = "daemon")]
pub(crate) fn wait_for_daemon_ready(
    ag_dir: &Path,
    timeout_ms: u64,
) -> AgResult<ag_daemon::DaemonBackend> {
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    while Instant::now() < deadline {
        if let Some(client) = ag_daemon::DaemonBackend::probe(ag_dir, 50) {
            return Ok(client);
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    Err(AgError::DaemonUnavailable {
        message: format!("daemon did not become ready within {timeout_ms}ms"),
    })
}

macro_rules! dispatch_backend {
    ($self:expr, $method:ident ( $($arg:expr),* )) => {
        match $self {
            Self::Direct(b) => b.$method($($arg),*),
            #[cfg(feature = "daemon")]
            Self::Daemon(b) => b.$method($($arg),*),
        }
    };
}

impl CoordBackend for Backend {
    fn session_start(&self, req: SessionStartRequest) -> AgResult<SessionStartReport> {
        dispatch_backend!(self, session_start(req))
    }

    fn session_list(&self, include_all: bool) -> AgResult<Vec<Session>> {
        dispatch_backend!(self, session_list(include_all))
    }

    fn session_discard(&self, session_id: &str) -> AgResult<SessionDiscardReport> {
        dispatch_backend!(self, session_discard(session_id))
    }

    fn checkpoint_create(&self, req: CheckpointCreateRequest) -> AgResult<Checkpoint> {
        dispatch_backend!(self, checkpoint_create(req))
    }

    fn checkpoint_list(&self, session_id: &str) -> AgResult<Vec<Checkpoint>> {
        dispatch_backend!(self, checkpoint_list(session_id))
    }

    fn checkpoint_rollback(
        &self,
        req: CheckpointRollbackRequest,
    ) -> AgResult<CheckpointRollbackReport> {
        dispatch_backend!(self, checkpoint_rollback(req))
    }

    fn verify_run(&self, req: VerifyRunRequest) -> AgResult<VerifyReport> {
        dispatch_backend!(self, verify_run(req))
    }

    fn promote(&self, req: PromoteRequest) -> AgResult<PromoteReport> {
        dispatch_backend!(self, promote(req))
    }

    fn output_read(
        &self,
        ref_id: &str,
        offset: usize,
        limit: Option<usize>,
    ) -> AgResult<OutputSliceReport> {
        dispatch_backend!(self, output_read(ref_id, offset, limit))
    }

    fn repo_map(&self, opts: MapOptions) -> AgResult<MapReport> {
        dispatch_backend!(self, repo_map(opts))
    }

    fn diff_session(&self, req: DiffRequest) -> AgResult<DiffReport> {
        dispatch_backend!(self, diff_session(req))
    }

    fn lease_claim(&self, req: LeaseClaimRequest) -> AgResult<LeaseClaimReport> {
        dispatch_backend!(self, lease_claim(req))
    }

    fn lease_release(&self, session_id: &str, files: &[String]) -> AgResult<LeaseReleaseReport> {
        dispatch_backend!(self, lease_release(session_id, files))
    }

    fn lease_list(&self, file_filter: Option<&str>) -> AgResult<Vec<Lease>> {
        dispatch_backend!(self, lease_list(file_filter))
    }

    fn bus_publish(&self, req: BusPublishRequest) -> AgResult<BusEvent> {
        dispatch_backend!(self, bus_publish(req))
    }

    fn bus_poll(&self, req: BusPollRequest) -> AgResult<BusPollReport> {
        dispatch_backend!(self, bus_poll(req))
    }

    fn ticket_open(&self, req: TicketOpenRequest) -> AgResult<ConflictTicket> {
        dispatch_backend!(self, ticket_open(req))
    }

    fn ticket_reply(&self, req: TicketReplyRequest) -> AgResult<ConflictTicket> {
        dispatch_backend!(self, ticket_reply(req))
    }

    fn ticket_resolve(&self, ticket_id: &str, note: Option<&str>) -> AgResult<ConflictTicket> {
        dispatch_backend!(self, ticket_resolve(ticket_id, note))
    }

    fn ticket_list(&self, status: Option<TicketStatus>) -> AgResult<Vec<ConflictTicket>> {
        dispatch_backend!(self, ticket_list(status))
    }

    fn stats(&self, since_s: u64) -> AgResult<StatsReport> {
        dispatch_backend!(self, stats(since_s))
    }

    fn analyze(&self, session_id: Option<&str>) -> AgResult<AnalyzeReport> {
        dispatch_backend!(self, analyze(session_id))
    }

    fn check_conflicts(&self, session_id: Option<&str>) -> AgResult<ShadowMergeReport> {
        dispatch_backend!(self, check_conflicts(session_id))
    }

    fn workspace_sync(&self, req: WorkspaceSyncRequest) -> AgResult<WorkspaceSyncReport> {
        dispatch_backend!(self, workspace_sync(req))
    }
}
