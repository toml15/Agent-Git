//! @ag:role Static enum dispatch selecting `DirectBackend` (and future Phase 3 `DaemonBackend`) without trait objects.
//! @ag:gotcha Never introduce `Box<dyn CoordBackend>` on CLI hot paths; use static enum dispatch.

use ag_core::repo::RepoContext;
use ag_core::{CoordBackend, DirectBackend};
use ag_types::{
    AgError, AgResult, AnalyzeReport, BackendMode, BusEvent, BusPollReport, BusPollRequest,
    BusPublishRequest, Checkpoint, CheckpointCreateRequest, CheckpointRollbackReport,
    CheckpointRollbackRequest, Config, ConflictTicket, DiffReport, DiffRequest, Lease,
    LeaseClaimReport, LeaseClaimRequest, LeaseReleaseReport, MapOptions, MapReport,
    OutputSliceReport, PromoteReport, PromoteRequest, Session, SessionDiscardReport,
    SessionStartReport, SessionStartRequest, StatsReport, TicketOpenRequest, TicketReplyRequest,
    TicketStatus, VerifyReport, VerifyRunRequest,
};

/// Static-dispatch coordination backend selected at CLI startup.
#[derive(Debug)]
pub enum Backend {
    Direct(DirectBackend),
}

impl Backend {
    /// Resolves and constructs the active backend according to `config.mode.backend`.
    ///
    /// # Errors
    /// Returns [`AgError::DaemonUnavailable`] (exit code `7`) if `--daemon` / `mode.backend = "daemon"` is required.
    pub fn select(repo_ctx: RepoContext, config: Config) -> AgResult<Self> {
        match config.mode.backend {
            BackendMode::Standalone | BackendMode::Auto => {
                Ok(Self::Direct(DirectBackend::new(repo_ctx, config)))
            }
            BackendMode::Daemon => Err(AgError::DaemonUnavailable {
                message: "daemon backend requested, but no daemon is running (daemon server activates in Phase 3)".to_string(),
            }),
        }
    }

    /// Canonical backend name reported in JSON envelopes and tracing spans.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Direct(_) => "direct",
        }
    }
}

impl CoordBackend for Backend {
    fn session_start(&self, req: SessionStartRequest) -> AgResult<SessionStartReport> {
        match self {
            Self::Direct(b) => b.session_start(req),
        }
    }

    fn session_list(&self, include_all: bool) -> AgResult<Vec<Session>> {
        match self {
            Self::Direct(b) => b.session_list(include_all),
        }
    }

    fn session_discard(&self, session_id: &str) -> AgResult<SessionDiscardReport> {
        match self {
            Self::Direct(b) => b.session_discard(session_id),
        }
    }

    fn checkpoint_create(&self, req: CheckpointCreateRequest) -> AgResult<Checkpoint> {
        match self {
            Self::Direct(b) => b.checkpoint_create(req),
        }
    }

    fn checkpoint_list(&self, session_id: &str) -> AgResult<Vec<Checkpoint>> {
        match self {
            Self::Direct(b) => b.checkpoint_list(session_id),
        }
    }

    fn checkpoint_rollback(
        &self,
        req: CheckpointRollbackRequest,
    ) -> AgResult<CheckpointRollbackReport> {
        match self {
            Self::Direct(b) => b.checkpoint_rollback(req),
        }
    }

    fn verify_run(&self, req: VerifyRunRequest) -> AgResult<VerifyReport> {
        match self {
            Self::Direct(b) => b.verify_run(req),
        }
    }

    fn promote(&self, req: PromoteRequest) -> AgResult<PromoteReport> {
        match self {
            Self::Direct(b) => b.promote(req),
        }
    }

    fn output_read(
        &self,
        ref_id: &str,
        offset: usize,
        limit: Option<usize>,
    ) -> AgResult<OutputSliceReport> {
        match self {
            Self::Direct(b) => b.output_read(ref_id, offset, limit),
        }
    }

    fn repo_map(&self, opts: MapOptions) -> AgResult<MapReport> {
        match self {
            Self::Direct(b) => b.repo_map(opts),
        }
    }

    fn diff_session(&self, req: DiffRequest) -> AgResult<DiffReport> {
        match self {
            Self::Direct(b) => b.diff_session(req),
        }
    }

    fn lease_claim(&self, req: LeaseClaimRequest) -> AgResult<LeaseClaimReport> {
        match self {
            Self::Direct(b) => b.lease_claim(req),
        }
    }

    fn lease_release(&self, session_id: &str, files: &[String]) -> AgResult<LeaseReleaseReport> {
        match self {
            Self::Direct(b) => b.lease_release(session_id, files),
        }
    }

    fn lease_list(&self, file_filter: Option<&str>) -> AgResult<Vec<Lease>> {
        match self {
            Self::Direct(b) => b.lease_list(file_filter),
        }
    }

    fn bus_publish(&self, req: BusPublishRequest) -> AgResult<BusEvent> {
        match self {
            Self::Direct(b) => b.bus_publish(req),
        }
    }

    fn bus_poll(&self, req: BusPollRequest) -> AgResult<BusPollReport> {
        match self {
            Self::Direct(b) => b.bus_poll(req),
        }
    }

    fn ticket_open(&self, req: TicketOpenRequest) -> AgResult<ConflictTicket> {
        match self {
            Self::Direct(b) => b.ticket_open(req),
        }
    }

    fn ticket_reply(&self, req: TicketReplyRequest) -> AgResult<ConflictTicket> {
        match self {
            Self::Direct(b) => b.ticket_reply(req),
        }
    }

    fn ticket_resolve(&self, ticket_id: &str, note: Option<&str>) -> AgResult<ConflictTicket> {
        match self {
            Self::Direct(b) => b.ticket_resolve(ticket_id, note),
        }
    }

    fn ticket_list(&self, status: Option<TicketStatus>) -> AgResult<Vec<ConflictTicket>> {
        match self {
            Self::Direct(b) => b.ticket_list(status),
        }
    }

    fn stats(&self, since_s: u64) -> AgResult<StatsReport> {
        match self {
            Self::Direct(b) => b.stats(since_s),
        }
    }

    fn analyze(&self, session_id: Option<&str>) -> AgResult<AnalyzeReport> {
        match self {
            Self::Direct(b) => b.analyze(session_id),
        }
    }
}
