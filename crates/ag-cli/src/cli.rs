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

/// Phase 0 CLI subcommands.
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
