//! @ag:role Token-bounded output envelopes, UTF-8 safe byte truncation, and phase timing structs.
//! @ag:gotcha Truncation must always cut on valid UTF-8 char boundaries and never corrupt JSON envelopes.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use crate::error::{AgError, ExitCode};

/// Default multiplier converting `--max-tokens` to byte budget (`~4 bytes/token`).
pub const BYTES_PER_TOKEN: usize = 4;

/// Effective output byte cap for a command invocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputBudget {
    /// Maximum allowed bytes (`0` means unlimited).
    pub max_bytes: usize,
    /// True when the user explicitly requested a budget via `--max-tokens` or `--max-output-bytes`.
    pub explicit: bool,
}

impl OutputBudget {
    /// Builds a budget from explicit byte cap (`0` = unlimited).
    #[must_use]
    pub const fn from_bytes(max_bytes: usize, explicit: bool) -> Self {
        Self {
            max_bytes,
            explicit,
        }
    }

    /// Converts a token cap into bytes using `tokens * 4` (saturating).
    #[must_use]
    pub const fn from_tokens(max_tokens: usize) -> Self {
        Self {
            max_bytes: max_tokens.saturating_mul(BYTES_PER_TOKEN),
            explicit: true,
        }
    }

    /// Returns `true` if a non-zero byte limit is active.
    #[must_use]
    pub const fn is_bounded(self) -> bool {
        self.max_bytes > 0
    }
}

/// Result of bounding a text payload to an [`OutputBudget`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TruncatedOutput {
    /// Bounded content safe to emit to stdout or return in an MCP response.
    pub content: String,
    /// Whether the original content exceeded the budget and was truncated.
    pub truncated: bool,
    /// Original byte length prior to truncation.
    pub raw_bytes: usize,
    /// Emitted byte length after truncation.
    pub emitted_bytes: usize,
    /// Optional SQLite `output_blobs.id` pointer (`out_<ulid>`) where full output was persisted.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub full_ref: Option<String>,
}

/// Truncates `text` to at most `max_bytes` on a valid UTF-8 character boundary.
///
/// If `max_bytes == 0` or `text.len() <= max_bytes`, returns the input untouched.
#[must_use]
pub fn truncate_utf8_to_bytes(text: &str, max_bytes: usize) -> TruncatedOutput {
    let raw_bytes = text.len();
    if max_bytes == 0 || raw_bytes <= max_bytes {
        return TruncatedOutput {
            content: text.to_string(),
            truncated: false,
            raw_bytes,
            emitted_bytes: raw_bytes,
            full_ref: None,
        };
    }

    let suffix = "\n...[truncated]";
    let content = if max_bytes <= suffix.len() {
        let mut end = max_bytes;
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        text[..end].to_string()
    } else {
        let mut end = max_bytes - suffix.len();
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        let mut out = String::with_capacity(end + suffix.len());
        out.push_str(&text[..end]);
        out.push_str(suffix);
        out
    };

    let emitted_bytes = content.len();
    TruncatedOutput {
        content,
        truncated: true,
        raw_bytes,
        emitted_bytes,
        full_ref: None,
    }
}

/// Per-phase millisecond timings attached when `--timing` is enabled.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PhaseTimings {
    /// Ordered map of phase name -> duration in milliseconds.
    #[serde(flatten)]
    pub phases_ms: BTreeMap<String, f64>,
}

impl PhaseTimings {
    /// Creates an empty timing map.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a phase duration in milliseconds (rounded to 3 decimal places for clean output).
    pub fn record(&mut self, phase: impl Into<String>, duration: std::time::Duration) {
        let ms = (duration.as_secs_f64() * 1_000_000.0).round() / 1_000.0;
        self.phases_ms.insert(phase.into(), ms);
    }

    /// Returns `true` if no phases were recorded.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.phases_ms.is_empty()
    }
}

/// Structured error payload included in JSON envelopes when `ok == false`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandErrorPayload {
    /// Numeric exit code (`1`..=`8`).
    pub exit_code: u8,
    /// Canonical uppercase error code constant (e.g. `FEATURE_DISABLED`).
    pub code: String,
    /// Human-readable error message.
    pub message: String,
    /// Optional remediation hint.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

impl CommandErrorPayload {
    /// Builds a structured error payload from an [`AgError`].
    #[must_use]
    pub fn from_error(err: &AgError) -> Self {
        let code = err.exit_code();
        Self {
            exit_code: code.code(),
            code: code.name().to_string(),
            message: err.to_string(),
            hint: err.hint().map(ToOwned::to_owned),
        }
    }

    /// Builds a structured error payload from an explicit exit code and message.
    #[must_use]
    pub fn new(exit_code: ExitCode, message: impl Into<String>, hint: Option<String>) -> Self {
        Self {
            exit_code: exit_code.code(),
            code: exit_code.name().to_string(),
            message: message.into(),
            hint,
        }
    }
}

/// Canonical JSON/compact command output envelope defined in `docs/OBSERVABILITY.md`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommandOutput<T> {
    /// `true` on success, `false` on error.
    pub ok: bool,
    /// Dotted command identifier (e.g., `init`, `doctor.run`, `doctor.config`).
    pub command: String,
    /// Active execution backend (`direct` or `daemon`).
    pub backend: String,
    /// Command-specific structured payload.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<T>,
    /// Error details when `ok == false`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<CommandErrorPayload>,
    /// `true` when output was truncated to fit the active byte/token budget.
    pub truncated: bool,
    /// SQLite `output_blobs` pointer (`out_<ulid>`) when full output was persisted.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub full_ref: Option<String>,
    /// Optional per-phase latency breakdown when `--timing` is active.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timing_ms: Option<PhaseTimings>,
}

impl<T> CommandOutput<T> {
    /// Creates a successful command output envelope.
    #[must_use]
    pub fn ok(command: impl Into<String>, backend: impl Into<String>, data: T) -> Self {
        Self {
            ok: true,
            command: command.into(),
            backend: backend.into(),
            data: Some(data),
            error: None,
            truncated: false,
            full_ref: None,
            timing_ms: None,
        }
    }

    /// Creates a failed command output envelope.
    #[must_use]
    pub fn err(
        command: impl Into<String>,
        backend: impl Into<String>,
        error: CommandErrorPayload,
    ) -> Self {
        Self {
            ok: false,
            command: command.into(),
            backend: backend.into(),
            data: None,
            error: Some(error),
            truncated: false,
            full_ref: None,
            timing_ms: None,
        }
    }

    /// Attaches timing breakdown if non-empty.
    #[must_use]
    pub fn with_timing(mut self, timings: PhaseTimings) -> Self {
        if !timings.is_empty() {
            self.timing_ms = Some(timings);
        }
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncate_respects_utf8_boundaries() {
        // Multi-byte UTF-8 characters (4 bytes each)
        let text = "🦀🦀🦀🦀🦀🦀🦀🦀🦀🦀";
        let truncated = truncate_utf8_to_bytes(text, 20);
        assert!(truncated.truncated);
        assert!(truncated.emitted_bytes <= 20);
        assert!(std::str::from_utf8(truncated.content.as_bytes()).is_ok());
    }

    #[test]
    fn zero_budget_means_unlimited() {
        let text = "hello world";
        let out = truncate_utf8_to_bytes(text, 0);
        assert!(!out.truncated);
        assert_eq!(out.content, text);
    }

    #[test]
    fn tokens_budget_multiplies_by_four() {
        let budget = OutputBudget::from_tokens(250);
        assert_eq!(budget.max_bytes, 1000);
        assert!(budget.explicit);
        assert!(budget.is_bounded());
    }
}
