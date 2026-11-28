//! @ag:role Typed error taxonomy, disabled-feature contract, and deterministic exit codes (0..=8).
//! @ag:gotcha Exit code mappings are a stable external contract for agents; never renumber variants.

use serde::{Deserialize, Serialize};
use std::fmt;
use thiserror::Error;

/// Deterministic process exit codes defined in `docs/OBSERVABILITY.md`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum ExitCode {
    /// `0` — Success.
    Ok = 0,
    /// `1` — Unexpected runtime/internal error.
    GeneralError = 1,
    /// `2` — Invalid CLI arguments or malformed config.
    UsageError = 2,
    /// `3` — Not a Git repo or `.ag/` not initialized.
    RepoNotInitialized = 3,
    /// `4` — Lease collision (strict mode) or shadow-merge conflict.
    ConflictDetected = 4,
    /// `5` — Verification gate failed (tests/linter/strict repo-map check non-zero).
    VerifyFailed = 5,
    /// `6` — Invoked feature disabled via config or compile-time flag.
    FeatureDisabled = 6,
    /// `7` — `--daemon` required, socket unreachable, and auto-spawn disabled.
    DaemonUnavailable = 7,
    /// `8` — SQLite busy timeout or file lock contention exceeded.
    LockTimeout = 8,
}

impl ExitCode {
    /// Returns the numeric process exit code (`0`..=`8`).
    #[must_use]
    pub const fn code(self) -> u8 {
        self as u8
    }

    /// Returns the canonical uppercase constant name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Ok => "OK",
            Self::GeneralError => "GENERAL_ERROR",
            Self::UsageError => "USAGE_ERROR",
            Self::RepoNotInitialized => "REPO_NOT_INITIALIZED",
            Self::ConflictDetected => "CONFLICT_DETECTED",
            Self::VerifyFailed => "VERIFY_FAILED",
            Self::FeatureDisabled => "FEATURE_DISABLED",
            Self::DaemonUnavailable => "DAEMON_UNAVAILABLE",
            Self::LockTimeout => "LOCK_TIMEOUT",
        }
    }
}

impl From<ExitCode> for std::process::ExitCode {
    fn from(value: ExitCode) -> Self {
        Self::from(value.code())
    }
}

/// Reason why a feature is unavailable when explicitly invoked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DisabledReason {
    /// Disabled in runtime configuration (`.ag/config.toml`, env var, or CLI flag).
    RuntimeConfig,
    /// Excluded at compile time via Cargo feature flags.
    CompileTime,
}

impl fmt::Display for DisabledReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RuntimeConfig => f.write_str("runtime configuration"),
            Self::CompileTime => f.write_str("compile-time Cargo features"),
        }
    }
}

/// Canonical typed error for all `agent-git` library and CLI operations.
#[derive(Debug, Error)]
pub enum AgError {
    /// Invalid CLI usage or malformed configuration.
    #[error("configuration error: {message}")]
    Config { message: String },

    /// Invalid CLI arguments or usage error.
    #[error("usage error: {message}")]
    Usage { message: String },

    /// Current path is not inside a Git repository.
    #[error("not a git repository: {path}")]
    NotAGitRepo { path: String },

    /// `.ag/` runtime directory or state database has not been initialized.
    #[error("agent-git not initialized in repository {repo_root}; run `ag init` first")]
    RepoNotInitialized { repo_root: String },

    /// Lease collision or shadow-merge conflict detected.
    #[error("conflict detected: {message}")]
    ConflictDetected { message: String },

    /// Verification command or strict repo-map check failed.
    #[error("verification failed: {message}")]
    VerifyFailed { message: String },

    /// Explicitly invoked feature is disabled either at runtime or compile-time.
    #[error("feature `{feature}` is disabled via {reason}: {hint}")]
    FeatureDisabled {
        feature: String,
        reason: DisabledReason,
        hint: String,
    },

    /// Daemon mode was requested, socket is unreachable, and auto-spawn is disabled.
    #[error("daemon unavailable: {message}")]
    DaemonUnavailable { message: String },

    /// SQLite busy timeout or lock acquisition timeout exceeded.
    #[error("lock timeout: {message}")]
    LockTimeout { message: String },

    /// Underlying Git operation failure.
    #[error("git error: {message}")]
    Git { message: String },

    /// Underlying SQLite storage failure.
    #[error("storage error: {message}")]
    Storage { message: String },

    /// Filesystem or OS I/O failure.
    #[error("I/O error ({context}): {source}")]
    Io {
        context: String,
        #[source]
        source: std::io::Error,
    },

    /// Serialization or deserialization error.
    #[error("serialization error: {message}")]
    Serialization { message: String },

    /// Catch-all internal error.
    #[error("internal error: {message}")]
    Internal { message: String },
}

impl AgError {
    /// Maps this error to its deterministic [`ExitCode`].
    #[must_use]
    pub const fn exit_code(&self) -> ExitCode {
        match self {
            Self::Config { .. } | Self::Usage { .. } => ExitCode::UsageError,
            Self::NotAGitRepo { .. } | Self::RepoNotInitialized { .. } => {
                ExitCode::RepoNotInitialized
            }
            Self::ConflictDetected { .. } => ExitCode::ConflictDetected,
            Self::VerifyFailed { .. } => ExitCode::VerifyFailed,
            Self::FeatureDisabled { .. } => ExitCode::FeatureDisabled,
            Self::DaemonUnavailable { .. } => ExitCode::DaemonUnavailable,
            Self::LockTimeout { .. } => ExitCode::LockTimeout,
            Self::Git { .. }
            | Self::Storage { .. }
            | Self::Io { .. }
            | Self::Serialization { .. }
            | Self::Internal { .. } => ExitCode::GeneralError,
        }
    }

    /// Returns an optional actionable hint for the user or agent.
    #[must_use]
    pub fn hint(&self) -> Option<&str> {
        match self {
            Self::FeatureDisabled { hint, .. } => Some(hint.as_str()),
            Self::RepoNotInitialized { .. } => Some("Run `ag init` inside this Git repository."),
            Self::NotAGitRepo { .. } => {
                Some("Run inside a Git repository or initialize one with `git init`.")
            }
            _ => None,
        }
    }

    /// Helper constructor for [`AgError::Io`].
    #[must_use]
    pub fn io(context: impl Into<String>, source: std::io::Error) -> Self {
        Self::Io {
            context: context.into(),
            source,
        }
    }

    /// Helper constructor for [`AgError::FeatureDisabled`].
    #[must_use]
    pub fn feature_disabled(
        feature: impl Into<String>,
        reason: DisabledReason,
        hint: impl Into<String>,
    ) -> Self {
        Self::FeatureDisabled {
            feature: feature.into(),
            reason,
            hint: hint.into(),
        }
    }
}

/// Convenience result alias used across all `agent-git` crates.
pub type AgResult<T> = Result<T, AgError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_codes_match_specification() {
        assert_eq!(ExitCode::Ok.code(), 0);
        assert_eq!(ExitCode::GeneralError.code(), 1);
        assert_eq!(ExitCode::UsageError.code(), 2);
        assert_eq!(ExitCode::RepoNotInitialized.code(), 3);
        assert_eq!(ExitCode::ConflictDetected.code(), 4);
        assert_eq!(ExitCode::VerifyFailed.code(), 5);
        assert_eq!(ExitCode::FeatureDisabled.code(), 6);
        assert_eq!(ExitCode::DaemonUnavailable.code(), 7);
        assert_eq!(ExitCode::LockTimeout.code(), 8);
    }

    #[test]
    fn error_variants_map_to_deterministic_exit_codes() {
        assert_eq!(
            AgError::Config {
                message: "bad toml".into()
            }
            .exit_code(),
            ExitCode::UsageError
        );
        assert_eq!(
            AgError::NotAGitRepo { path: ".".into() }.exit_code(),
            ExitCode::RepoNotInitialized
        );
        assert_eq!(
            AgError::RepoNotInitialized {
                repo_root: ".".into()
            }
            .exit_code(),
            ExitCode::RepoNotInitialized
        );
        assert_eq!(
            AgError::ConflictDetected {
                message: "overlap".into()
            }
            .exit_code(),
            ExitCode::ConflictDetected
        );
        assert_eq!(
            AgError::VerifyFailed {
                message: "test failed".into()
            }
            .exit_code(),
            ExitCode::VerifyFailed
        );
        assert_eq!(
            AgError::feature_disabled(
                "comms",
                DisabledReason::RuntimeConfig,
                "Set features.comms = true"
            )
            .exit_code(),
            ExitCode::FeatureDisabled
        );
        assert_eq!(
            AgError::DaemonUnavailable {
                message: "not running".into()
            }
            .exit_code(),
            ExitCode::DaemonUnavailable
        );
        assert_eq!(
            AgError::LockTimeout {
                message: "sqlite busy".into()
            }
            .exit_code(),
            ExitCode::LockTimeout
        );
        assert_eq!(
            AgError::Internal {
                message: "unexpected".into()
            }
            .exit_code(),
            ExitCode::GeneralError
        );
    }
}
