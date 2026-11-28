//! @ag:role Pure synchronous data model, configuration, error, protocol, and output-budget types.
//! @ag:gotcha Must stay 100% synchronous with zero heavy or async dependencies (no tokio, gix, rusqlite).

pub mod config;
pub mod domain;
pub mod error;
pub mod output;
pub mod protocol;

pub use config::{
    BackendMode, CliConfigOverrides, Config, ConfigEntry, ConfigSource, FeaturesConfig,
    LimitsConfig, ModeConfig, ObservabilityConfig, OutputFormat, RepoMapConfig, RepoMapVerifyMode,
    ResolvedConfig, TraceExport, Verbosity, VerifyConfig,
};
pub use domain::{
    new_prefixed_id, BusEvent, CheckStatus, Checkpoint, CompileFeatures, ConflictTicket,
    DoctorCheck, DoctorReport, InitReport, Lease, OutputBlobRef, RepoMap, Session, SessionStatus,
    TicketStatus, VerifyStatus,
};
pub use error::{AgError, AgResult, DisabledReason, ExitCode};
pub use output::{
    truncate_utf8_to_bytes, CommandErrorPayload, CommandOutput, OutputBudget, PhaseTimings,
    TruncatedOutput,
};
pub use protocol::{RpcError, RpcNotification, RpcRequest, RpcResponse};
