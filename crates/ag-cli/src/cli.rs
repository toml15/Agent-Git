//! @ag:role Clap CLI argument definitions, global verbosity/budget/toggle flags, and config override mapping.
//! @ag:gotcha Global flags must be marked `global = true` so agents can place them before or after subcommands.

use ag_types::{BackendMode, CliConfigOverrides, Config, OutputBudget, OutputFormat, Verbosity};
use clap::{ArgAction, Parser, Subcommand, ValueEnum};
use std::path::PathBuf;

/// `agent-git` (`ag`) — Agent-native, Git-compatible coordination, context, and safety CLI.
#[derive(Debug, Parser)]
#[command(name = "ag", version, about, long_about = None)]
#[allow(clippy::struct_excessive_bools)]
pub struct Cli {
    /// Output format written exclusively to stdout (`human`, `json`, `jsonl`, `compact`).
    #[arg(long, global = true, value_enum)]
    pub format: Option<OutputFormatArg>,

    /// Token budget for bounded outputs (~4 bytes/token; overrides `limits.max_output_bytes`).
    #[arg(long, global = true, conflicts_with = "max_output_bytes")]
    pub max_tokens: Option<usize>,

    /// Explicit byte cap for bounded outputs (`0` disables truncation).
    #[arg(long, global = true, conflicts_with = "max_tokens")]
    pub max_output_bytes: Option<usize>,

    /// Decrease log verbosity on stderr (`-q` = error, `-qq` = off).
    #[arg(short = 'q', long = "quiet", global = true, action = ArgAction::Count, conflicts_with = "verbose")]
    pub quiet: u8,

    /// Increase log verbosity on stderr (`-v` = info, `-vv` = debug, `-vvv` = trace).
    #[arg(short = 'v', long = "verbose", global = true, action = ArgAction::Count, conflicts_with = "quiet")]
    pub verbose: u8,

    /// Emit per-phase latency breakdown to stderr (and `timing_ms` in JSON/compact output).
    #[arg(long, global = true)]
    pub timing: bool,

    /// Export full tracing span tree to a JSONL or Chrome Trace (`ui.perfetto.dev`) file.
    #[arg(long = "trace-out", global = true, value_name = "PATH")]
    pub trace_out: Option<PathBuf>,

    /// Force synchronous standalone execution (never touch daemon sockets).
    #[arg(long, global = true, conflicts_with = "daemon")]
    pub standalone: bool,

    /// Require daemon execution backend.
    #[arg(long, global = true, conflicts_with = "standalone")]
    pub daemon: bool,

    /// Disable multi-agent event bus & conflict tickets for this invocation.
    #[arg(long = "no-comms", global = true)]
    pub no_comms: bool,

    /// Disable deterministic repository map generation/hooks for this invocation.
    #[arg(long = "no-repo-map", global = true)]
    pub no_repo_map: bool,

    /// Disable tree-sitter AST symbol leases for this invocation.
    #[arg(long = "no-ast-leases", global = true)]
    pub no_ast_leases: bool,

    /// Disable speculative shadow-merge conflict checks for this invocation.
    #[arg(long = "no-shadow-merge", global = true)]
    pub no_shadow_merge: bool,

    /// Operate on the Git repository at the given path instead of the current directory.
    #[arg(short = 'C', long = "repo", global = true, value_name = "PATH")]
    pub repo: Option<PathBuf>,

    #[command(subcommand)]
    pub command: Commands,
}

/// Supported CLI `--format` values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum OutputFormatArg {
    Human,
    Json,
    Jsonl,
    Compact,
}

impl From<OutputFormatArg> for OutputFormat {
    fn from(value: OutputFormatArg) -> Self {
        match value {
            OutputFormatArg::Human => Self::Human,
            OutputFormatArg::Json => Self::Json,
            OutputFormatArg::Jsonl => Self::Jsonl,
            OutputFormatArg::Compact => Self::Compact,
        }
    }
}

/// CLI subcommands (Phase 0 + Phase 1 pure-CLI core).
#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Initialize `.ag/`, SQLite WAL state database, migrations, and `.git/info/exclude`.
    Init,

    /// Inspect repository, SQLite WAL, daemon, worktree, and resolved configuration health.
    Doctor {
        /// Include the full resolved configuration table with 5-layer provenance.
        #[arg(long)]
        config: bool,

        /// Apply safe automated repairs (WAL checkpoint, prune expired blobs, clean stale socket).
        #[arg(long)]
        fix: bool,
    },

    /// Manage isolated agent worktree sessions (`start`, `list`, `discard`).
    Session {
        #[command(subcommand)]
        action: SessionCommand,
    },

    /// Manage fast speculative checkpoints inside a session (`create`, `list`, `rollback`).
    Checkpoint {
        #[command(subcommand)]
        action: CheckpointCommand,
    },

    /// Run configured verification commands inside a session worktree and persist full logs.
    Verify {
        /// Target active session ID (e.g. `ses_01J...`).
        session_id: String,

        /// Optional specific checkpoint ID to associate the verification result with.
        #[arg(long)]
        checkpoint: Option<String>,

        /// Include the full verification log inline instead of bounded `stderr_tail`.
        #[arg(long)]
        full_log: bool,
    },

    /// Enforce verification gate and squash/apply a session as a clean commit onto a Git branch.
    Promote {
        /// Target active session ID (e.g. `ses_01J...`).
        session_id: String,

        /// Target Git branch to promote onto (defaults to host repository's current branch).
        #[arg(short = 't', long = "target")]
        target_branch: Option<String>,

        /// Commit message for the clean squashed Git commit.
        #[arg(short = 'm', long = "message")]
        message: String,

        /// Bypass the verification gate explicitly for this promotion.
        #[arg(long)]
        skip_verify: bool,
    },

    /// Retrieve bounded slices of persisted `output_blobs` stored on truncated or verify outputs.
    Output {
        /// Output blob reference ID (`out_01J...`).
        ref_id: String,

        /// Byte offset to start reading from.
        #[arg(long, default_value_t = 0)]
        offset: usize,

        /// Maximum number of bytes to return.
        #[arg(long)]
        limit: Option<usize>,
    },

    /// Generate, check, or emit the deterministic repository structure map (`STRUCTURE.md`).
    Map {
        /// Regenerate deterministic auto-blocks in `STRUCTURE.md` (preserving `<!-- ag:manual -->`).
        #[arg(long)]
        write: bool,

        /// Check for structure map drift or missing `@ag:role` annotations (exits `5` on drift).
        #[arg(long)]
        check: bool,

        /// Omit active SQLite leases overlay from compact/JSON output.
        #[arg(long = "no-leases")]
        no_leases: bool,
    },

    /// Display AST-first diff summary of changed files and symbols for a session.
    Diff {
        /// Target active session ID.
        session_id: String,

        /// Return compact AST-first changed symbol summary instead of raw hunks.
        #[arg(long)]
        summary: bool,
    },

    /// Manage atomic SQLite file-level and AST symbol-level intent leases.
    Lease {
        #[command(subcommand)]
        action: LeaseCommand,
    },

    /// Publish and poll multi-agent events via SQLite WAL (`feature = "comms"`).
    Bus {
        #[command(subcommand)]
        action: BusCommand,
    },

    /// Manage bounded-round multi-agent conflict tickets (`feature = "comms"`).
    Ticket {
        #[command(subcommand)]
        action: TicketCommand,
    },

    /// Display local efficiency, latency percentiles, and measured token savings (`feature = "analyze"`).
    Stats {
        /// Lookback window duration (e.g. `7d`, `24h`, `30m`, `3600s`).
        #[arg(long, default_value = "7d")]
        since: String,
    },

    /// Deep-dive post-mortem analysis across phases, conflict hotspots, retries, and comms (`feature = "analyze"`).
    Analyze {
        /// Optional session ID to focus the post-mortem on.
        session_id: Option<String>,
    },

    /// Run in-memory 3-way shadow-merge conflict checks across active session worktrees (`feature = "shadow-merge"`).
    #[command(name = "check-conflicts")]
    CheckConflicts {
        /// Optional session ID to scope pairwise conflict checks to.
        #[arg(long)]
        session: Option<String>,
    },

    /// Manage the optional local coordination daemon (`start`, `stop`, `status`; `feature = "daemon"`).
    Daemon {
        #[command(subcommand)]
        action: DaemonCommand,
    },

    /// Hidden internal entrypoint invoked when spawning the background daemon process.
    #[command(name = "__daemon-internal", hide = true)]
    DaemonInternal,

    /// Model Context Protocol server (`ag mcp serve`; `feature = "mcp"`).
    Mcp {
        #[command(subcommand)]
        action: McpCommand,
    },
}

/// Subcommands under `ag mcp`.
#[derive(Debug, Subcommand)]
pub enum McpCommand {
    /// Serve the 9 token-optimized MCP tools over stdio (JSON-RPC 2.0).
    Serve,
}

/// Subcommands under `ag daemon`.
#[derive(Debug, Subcommand)]
pub enum DaemonCommand {
    /// Start the local background coordination daemon (idempotent if already running).
    Start,
    /// Gracefully stop the running local daemon.
    Stop,
    /// Show live daemon status, PID, endpoint, uptime, and connected client count.
    Status,
}

/// Subcommands under `ag lease`.
#[derive(Debug, Subcommand)]
pub enum LeaseCommand {
    /// Atomically claim file-level or symbol-level intent leases with TTL and overlap warnings.
    Claim {
        /// Active session ID claiming the lease.
        #[arg(long)]
        session: String,

        /// One or more repo-relative file paths to claim.
        #[arg(long = "file", required = true)]
        files: Vec<String>,

        /// Optional AST symbol names (requires `ast_leases = true`; falls back to file-level otherwise).
        #[arg(long = "symbol")]
        symbols: Vec<String>,

        /// Human/agent-readable description of intended changes.
        #[arg(long)]
        intent: String,

        /// Lease TTL in seconds.
        #[arg(long, default_value_t = 300)]
        ttl: u64,

        /// Reject claim with exit code `4` (`CONFLICT_DETECTED`) if an active peer lease overlaps.
        #[arg(long)]
        strict: bool,
    },

    /// Release active leases held by a session.
    Release {
        /// Session ID releasing leases.
        #[arg(long)]
        session: String,

        /// Optional subset of file paths to release (omitting releases all leases for the session).
        #[arg(long = "file")]
        files: Vec<String>,
    },

    /// List all currently active (non-expired) leases.
    List {
        /// Optional repo-relative file path filter.
        #[arg(long)]
        file: Option<String>,
    },
}

/// Subcommands under `ag bus`.
#[derive(Debug, Subcommand)]
pub enum BusCommand {
    /// Publish a structured JSON event to the SQLite WAL event bus.
    Publish {
        /// Sender session ID.
        #[arg(long)]
        session: String,

        /// Event topic (e.g. `ContractReady`, `ConflictAlert`).
        #[arg(long)]
        topic: String,

        /// JSON payload string.
        #[arg(long, default_value = "{}")]
        payload: String,

        /// Optional Git commit SHA or ref associated with this event.
        #[arg(long = "checkpoint-ref")]
        checkpoint_ref: Option<String>,
    },

    /// Poll cursor-paginated events strictly after `--since <seq>` (or stream live with `--follow`).
    Poll {
        /// Cursor sequence number (`0` starts from the beginning).
        #[arg(long, default_value_t = 0)]
        since: i64,

        /// Optional topic filter(s).
        #[arg(long = "topic")]
        topics: Vec<String>,

        /// Maximum number of events returned per poll.
        #[arg(long, default_value_t = 50)]
        limit: usize,

        /// Stream live events as NDJSON/JSONL on stdout (push via daemon, or SQLite poll fallback in direct mode).
        #[arg(long)]
        follow: bool,

        /// Optional cap on streamed events when `--follow` is active (`0` = stream indefinitely).
        #[arg(long = "max-events", default_value_t = 0)]
        max_events: usize,
    },
}

/// Ticket status filter argument for `ag ticket list`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum TicketStatusArg {
    Open,
    Resolved,
    Escalated,
}

impl From<TicketStatusArg> for ag_types::TicketStatus {
    fn from(value: TicketStatusArg) -> Self {
        match value {
            TicketStatusArg::Open => Self::Open,
            TicketStatusArg::Resolved => Self::Resolved,
            TicketStatusArg::Escalated => Self::Escalated,
        }
    }
}

/// Subcommands under `ag ticket`.
#[derive(Debug, Subcommand)]
pub enum TicketCommand {
    /// Open a conflict ticket between two sessions on an overlapping file.
    Open {
        /// Repo-relative conflicting file path.
        #[arg(long)]
        file: String,

        /// First session ID (initiator).
        #[arg(long = "session-a")]
        session_a: String,

        /// Second session ID (peer).
        #[arg(long = "session-b")]
        session_b: String,

        /// Initial context/proposal message.
        #[arg(long)]
        message: String,

        /// Optional override for `limits.conflict_ticket_max_rounds`.
        #[arg(long = "max-rounds")]
        max_rounds: Option<u32>,
    },

    /// Append a reply round to an open conflict ticket (auto-escalates at `max_rounds`).
    Reply {
        /// Ticket ID (`tkt_...`).
        ticket_id: String,

        /// Replying session ID.
        #[arg(long)]
        session: String,

        /// Reply message.
        #[arg(long)]
        message: String,
    },

    /// Mark a conflict ticket resolved.
    Resolve {
        /// Ticket ID (`tkt_...`).
        ticket_id: String,

        /// Optional resolution summary note.
        #[arg(long)]
        note: Option<String>,
    },

    /// List conflict tickets (optionally filtered by status).
    List {
        /// Optional status filter (`open`, `resolved`, `escalated`).
        #[arg(long, value_enum)]
        status: Option<TicketStatusArg>,
    },
}

/// Subcommands under `ag session`.
#[derive(Debug, Subcommand)]
pub enum SessionCommand {
    /// Start a new isolated Git worktree session with deterministic `AG_PORT_BASE`.
    Start {
        /// Agent identifier owning this session.
        #[arg(long)]
        agent: String,

        /// High-level goal or intent of this session.
        #[arg(long)]
        intent: String,

        /// Optional model identifier for telemetry/audit metadata.
        #[arg(long)]
        model: Option<String>,

        /// Optional base Git revision (defaults to host `HEAD`).
        #[arg(long)]
        base: Option<String>,
    },

    /// List active sessions (or all historical sessions with `--all`).
    List {
        /// Include promoted and discarded sessions.
        #[arg(long)]
        all: bool,
    },

    /// Discard an active session and clean up its worktree and session ref.
    Discard {
        /// Session ID to discard.
        session_id: String,
    },

    /// Sync an active session worktree with a peer checkpoint via 3-way tree merge.
    Sync {
        /// Target active session ID to merge into.
        session_id: String,

        /// Peer checkpoint ref (e.g. `refs/ag/checkpoints/<peer>/<seq>`) or commit SHA.
        #[arg(long = "from")]
        peer_checkpoint_ref: String,
    },
}

/// Subcommands under `ag checkpoint`.
#[derive(Debug, Subcommand)]
pub enum CheckpointCommand {
    /// Snapshot the current session worktree into an immutable Git ref under `refs/ag/checkpoints/*`.
    Create {
        /// Target active session ID.
        session_id: String,

        /// Concise intent note describing this checkpoint.
        #[arg(short = 'm', long = "intent", alias = "message")]
        intent: String,
    },

    /// List all checkpoints created in a session.
    List {
        /// Session ID to inspect.
        session_id: String,
    },

    /// Restore a session worktree and ref to a previous checkpoint or base commit.
    Rollback {
        /// Target active session ID.
        session_id: String,

        /// Target checkpoint sequence number (`0` rolls back to `base_commit`).
        #[arg(long, conflicts_with_all = ["checkpoint", "to_base"])]
        seq: Option<u32>,

        /// Target checkpoint ULID (`chk_...`).
        #[arg(long, conflicts_with_all = ["seq", "to_base"])]
        checkpoint: Option<String>,

        /// Roll back all the way to the session's `base_commit`.
        #[arg(long, conflicts_with_all = ["seq", "checkpoint"])]
        to_base: bool,
    },
}

impl Cli {
    /// Builds Layer 5 [`CliConfigOverrides`] from parsed CLI flags.
    #[must_use]
    pub fn to_config_overrides(&self) -> CliConfigOverrides {
        let backend = if self.standalone {
            Some((BackendMode::Standalone, "--standalone"))
        } else if self.daemon {
            Some((BackendMode::Daemon, "--daemon"))
        } else {
            None
        };

        let max_output_bytes = if let Some(tokens) = self.max_tokens {
            Some((OutputBudget::from_tokens(tokens).max_bytes, "--max-tokens"))
        } else {
            self.max_output_bytes
                .map(|bytes| (bytes, "--max-output-bytes"))
        };

        let verbosity = if self.quiet >= 2 {
            Some((Verbosity::Off, "-qq"))
        } else if self.quiet == 1 {
            Some((Verbosity::Error, "-q"))
        } else {
            match self.verbose {
                0 => None,
                1 => Some((Verbosity::Info, "-v")),
                2 => Some((Verbosity::Debug, "-vv")),
                _ => Some((Verbosity::Trace, "-vvv")),
            }
        };

        CliConfigOverrides {
            backend,
            no_comms: self.no_comms,
            no_repo_map: self.no_repo_map,
            no_ast_leases: self.no_ast_leases,
            no_shadow_merge: self.no_shadow_merge,
            max_output_bytes,
            format: self.format.map(Into::into),
            verbosity,
            timing: self.timing,
        }
    }

    /// Computes the active [`OutputBudget`] from CLI flags and resolved config.
    #[must_use]
    pub const fn effective_budget(&self, config: &Config) -> OutputBudget {
        if let Some(tokens) = self.max_tokens {
            OutputBudget::from_tokens(tokens)
        } else if let Some(bytes) = self.max_output_bytes {
            OutputBudget::from_bytes(bytes, true)
        } else {
            OutputBudget::from_bytes(config.limits.max_output_bytes, false)
        }
    }
}
