//! @ag:role Strict stderr-only tracing subscriber initialization honoring `-q`/`-v`, `AG_LOG`, `NO_COLOR`, and `--trace-out`.
//! @ag:gotcha NEVER attach stdout as a writer here; all log output must go exclusively to stderr.

use ag_types::{TraceExport, Verbosity};
use serde::Serialize;
use std::collections::HashMap;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tracing::span::{Attributes, Id};
use tracing::Subscriber;
use tracing_subscriber::layer::{Context, SubscriberExt};
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, Layer};

/// Completed tracing span recorded for `--trace-out` JSONL or Chrome Trace export.
#[derive(Debug, Clone, Serialize)]
struct RecordedSpan {
    name: String,
    cat: String,
    ph: &'static str,
    ts: u64,
    dur: u64,
    pid: u32,
    tid: u32,
}

#[derive(Debug)]
struct ActiveSpan {
    name: String,
    cat: String,
    start_us: u64,
}

#[derive(Debug)]
struct TraceBuffer {
    origin: Instant,
    active: HashMap<u64, ActiveSpan>,
    completed: Vec<RecordedSpan>,
}

/// Lightweight custom tracing layer capturing span durations only when `--trace-out` is requested.
#[derive(Clone)]
struct TraceCollectorLayer {
    buf: Arc<Mutex<TraceBuffer>>,
}

impl<S> Layer<S> for TraceCollectorLayer
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    fn on_new_span(&self, attrs: &Attributes<'_>, id: &Id, _ctx: Context<'_, S>) {
        if let Ok(mut guard) = self.buf.lock() {
            let meta = attrs.metadata();
            let start_us = u64::try_from(guard.origin.elapsed().as_micros()).unwrap_or(u64::MAX);
            guard.active.insert(
                id.into_u64(),
                ActiveSpan {
                    name: meta.name().to_string(),
                    cat: meta.target().to_string(),
                    start_us,
                },
            );
        }
    }

    fn on_close(&self, id: Id, _ctx: Context<'_, S>) {
        if let Ok(mut guard) = self.buf.lock() {
            if let Some(span) = guard.active.remove(&id.into_u64()) {
                let end_us = u64::try_from(guard.origin.elapsed().as_micros()).unwrap_or(u64::MAX);
                let dur = end_us.saturating_sub(span.start_us).max(1);
                guard.completed.push(RecordedSpan {
                    name: span.name,
                    cat: span.cat,
                    ph: "X",
                    ts: span.start_us,
                    dur,
                    pid: std::process::id(),
                    tid: 1,
                });
            }
        }
    }
}

/// Guard returned by [`init_logging`] that flushes `--trace-out` spans on exit.
pub(crate) struct TraceExportGuard {
    out_path: Option<PathBuf>,
    export_mode: TraceExport,
    buf: Option<Arc<Mutex<TraceBuffer>>>,
}

impl TraceExportGuard {
    /// Writes collected tracing spans to the configured `--trace-out` file (if enabled).
    pub(crate) fn flush(&self) {
        let (Some(path), Some(buf)) = (&self.out_path, &self.buf) else {
            return;
        };
        let Ok(guard) = buf.lock() else {
            return;
        };

        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                let _ = std::fs::create_dir_all(parent);
            }
        }

        let is_jsonl = path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("jsonl"))
            || (self.export_mode == TraceExport::Jsonl
                && !path
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("json")));

        let payload = if is_jsonl {
            let mut out = String::new();
            for span in &guard.completed {
                if let Ok(line) = serde_json::to_string(span) {
                    out.push_str(&line);
                    out.push('\n');
                }
            }
            out
        } else {
            serde_json::to_string_pretty(&serde_json::json!({
                "traceEvents": guard.completed,
            }))
            .unwrap_or_else(|_| "{\"traceEvents\":[]}".to_string())
        };

        let _ = std::fs::write(path, payload);
    }
}

/// Initializes structured logging exclusively on `stderr` and optional `--trace-out` span recording.
///
/// Precedence: `AG_LOG` environment variable overrides resolved `verbosity`.
/// When `verbosity == Verbosity::Off`, `AG_LOG` is unset, and `trace_out` is `None`, logging short-circuits cleanly.
#[must_use]
pub(crate) fn init_logging(
    verbosity: Verbosity,
    trace_out: Option<&Path>,
    export_mode: TraceExport,
) -> TraceExportGuard {
    let env_filter = EnvFilter::try_from_env("AG_LOG").ok();

    if env_filter.is_none() && verbosity == Verbosity::Off && trace_out.is_none() {
        return TraceExportGuard {
            out_path: None,
            export_mode,
            buf: None,
        };
    }

    let filter = env_filter.unwrap_or_else(|| EnvFilter::new(verbosity.as_str()));
    let use_ansi = std::env::var_os("NO_COLOR").is_none() && std::io::stderr().is_terminal();

    let fmt_layer = tracing_subscriber::fmt::layer()
        .with_writer(std::io::stderr)
        .with_ansi(use_ansi)
        .with_target(true)
        .compact()
        .with_filter(filter);

    if let Some(path) = trace_out {
        let buf = Arc::new(Mutex::new(TraceBuffer {
            origin: Instant::now(),
            active: HashMap::new(),
            completed: Vec::new(),
        }));
        let collector = TraceCollectorLayer {
            buf: Arc::clone(&buf),
        };
        let _ = tracing_subscriber::registry()
            .with(fmt_layer)
            .with(collector)
            .try_init();
        TraceExportGuard {
            out_path: Some(path.to_path_buf()),
            export_mode,
            buf: Some(buf),
        }
    } else {
        let _ = tracing_subscriber::registry().with(fmt_layer).try_init();
        TraceExportGuard {
            out_path: None,
            export_mode,
            buf: None,
        }
    }
}
