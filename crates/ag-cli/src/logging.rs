//! @ag:role Strict stderr-only tracing subscriber initialization honoring `-q`/`-v`, `AG_LOG`, and `NO_COLOR`.
//! @ag:gotcha NEVER attach stdout as a writer here; all log output must go exclusively to stderr.

use ag_types::Verbosity;
use std::io::IsTerminal;
use tracing_subscriber::EnvFilter;

/// Initializes structured logging exclusively on `stderr`.
///
/// Precedence: `AG_LOG` environment variable overrides resolved `verbosity`.
/// When `verbosity == Verbosity::Off` and `AG_LOG` is unset, logging short-circuits at `off`.
pub fn init_logging(verbosity: Verbosity) {
    let filter = if let Ok(env_filter) = EnvFilter::try_from_env("AG_LOG") {
        env_filter
    } else {
        if verbosity == Verbosity::Off {
            return;
        }
        EnvFilter::new(verbosity.as_str())
    };

    let use_ansi = std::env::var_os("NO_COLOR").is_none() && std::io::stderr().is_terminal();

    let _ = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(filter)
        .with_ansi(use_ansi)
        .with_target(true)
        .compact()
        .try_init();
}
