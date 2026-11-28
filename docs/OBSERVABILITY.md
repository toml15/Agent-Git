# Observability, Verbosity & Analysis Specification (`agent-git`)

`agent-git` is operated by both **humans** and **autonomous AI agents**. Observability must therefore be machine-clean, token-bounded by default, and deeply inspectable on demand.

---

## 1. Strict `stdout` vs. `stderr` Stream Contract
- **`stdout`:** Exclusively command output (human-readable text OR valid JSON/JSONL when `--format json|jsonl|compact` is set).
  - Agents must be able to pipe `ag ... --format json | jq ...` without ever encountering log lines or ANSI escape codes.
- **`stderr`:** Exclusively structured logs (`tracing`), warnings, phase timings (`--timing`), and interactive progress indicators.
- Disable ANSI colors automatically when `NO_COLOR` is set or `!stderr.is_terminal()`.

---

## 2. Output Formats & Token-Budget Truncation Contract

### Supported Formats (`--format`)
- **`human`** (default on TTY): Concise, scannable tables/summaries.
- **`json`**: Single valid JSON envelope per command:
  ```json
  {
    "ok": true,
    "command": "verify.run",
    "backend": "direct",
    "data": { "passed": false, "failed_command": "cargo test", "stderr_tail": "..." },
    "truncated": true,
    "full_ref": "out_01J...",
    "timing_ms": { "total": 412.5, "verify": 408.1, "sqlite_write": 1.2 }
  }
  ```
- **`compact`**: Minimal-whitespace JSON with shortened payloads and automatic enforcement of `limits.max_output_bytes` (or `--max-tokens <n>`) to minimize LLM token consumption.
- **`jsonl`**: Streaming newline-delimited JSON (for `ag bus poll --follow` and `ag analyze --stream`).

### Global Output Budget Flags
- `--max-tokens <n>`: Converts to byte budget (`n * 4`) and overrides `limits.max_output_bytes` for the current command.
- `--max-output-bytes <n>`: Explicit byte cap (`0` disables truncation).
- When truncated, `agent-git` persists the full payload in SQLite `output_blobs` and returns `"truncated": true` + `"full_ref": "out_<ulid>"`.
- `ag output <ref_id> [--offset <bytes>] [--limit <bytes>]`: Retrieves bounded slices of a stored blob on demand.

---

## 3. Granular Verbosity & Module Filtering

| CLI Flag | Effective Level | What Is Emitted to `stderr` |
| :--- | :--- | :--- |
| `-q` / `--quiet` | `error` (or `off` with `-qq`) | Fatal errors only |
| *(default)* | `warn` | Warnings (e.g., lease overlap, stale worktree, map drift, fallback to direct) |
| `-v` | `info` | High-level lifecycle events (session start, backend chosen, verify pass/fail, map updated) |
| `-vv` | `debug` | Config provenance, IPC framing, SQLite transaction timings, Git ref updates |
| `-vvv` | `trace` | Raw SQLite queries, individual `gix` tree lookups, AST symbol spans, IPC payloads |

- **Fine-grained filter:** `AG_LOG` environment variable (standard `tracing_subscriber::EnvFilter` syntax), e.g.:
  `AG_LOG=ag_core::shadow=trace,ag_core::map=debug ag promote`
- **Span Convention:** Every core operation wraps execution in a `tracing::info_span!` with structured fields: `session_id`, `backend`, `op`, `duration_ms`.

---

## 4. Deterministic Exit Codes

| Code | Constant | Meaning |
| :--- | :--- | :--- |
| `0` | `OK` | Success |
| `1` | `GENERAL_ERROR` | Unexpected runtime/internal error |
| `2` | `USAGE_ERROR` | Invalid CLI arguments or malformed config |
| `3` | `REPO_NOT_INITIALIZED` | Not a Git repo or `.ag/` not initialized |
| `4` | `CONFLICT_DETECTED` | Lease collision (strict mode) or shadow-merge conflict |
| `5` | `VERIFY_FAILED` | Verification gate failed (tests/linter/strict repo-map check non-zero) |
| `6` | `FEATURE_DISABLED` | Invoked feature disabled via config or compile-time flag |
| `7` | `DAEMON_UNAVAILABLE` | `--daemon` required, socket unreachable, and auto-spawn disabled |
| `8` | `LOCK_TIMEOUT` | SQLite busy timeout or file lock contention exceeded |

---

## 5. Built-In Analysis & Diagnostic Commands

### `ag doctor [--fix] [--config]`
Checks system health and prints an actionable checklist:
- Git repo & `.git/info/exclude` integrity
- Orphaned worktrees (`.ag/worktrees/*` vs. active DB sessions)
- SQLite integrity (`PRAGMA quick_check`), WAL size, `output_blobs` size, and schema version
- Daemon status (PID alive? Socket responsive? Stale `.sock` file?)
- Active/expired leases
- Repo-map status (`STRUCTURE.md` drift check & count of source files missing `@ag:role`)
- `--config`: Prints full resolved configuration table with provenance (`default` / `repo` / `env` / `cli`)
- `--fix`: Cleans stale sockets, prunes dead worktrees & expired `output_blobs`, checkpoints SQLite WAL

### `ag stats [--since 7d]` (`feature = "analyze"`)
Displays compact efficiency & performance telemetry collected in SQLite:
- Command latency percentiles (`p50`, `p95`, `max`) grouped by command & backend (`direct` vs. `daemon`)
- Checkpoint count, promotion rate vs. rollback rate
- SQLite DB size & WAL size
- **Measured Token Savings:** Actual compact/MCP output bytes vs. estimated raw `git` / full-log output bytes (`~4 bytes/token`), plus count of truncation events that avoided context bloat

### `ag analyze [session-id]` (`feature = "analyze"`)
Deep-dive post-mortem for single or parallel multi-agent runs:
- Time breakdown per phase (`git`, `sqlite`, `verify`, `ipc`, `shadow_merge`, `repo_map`)
- File/symbol conflict hotspots across concurrent sessions
- Verification loop count (how many retries before passing)
- Bus message volume & conflict ticket resolution summary

### Ad-Hoc Profiling Flags (Available on Every Command)
- `--timing`: Prints per-phase latency breakdown to `stderr` (and includes `timing_ms` in JSON output).
- `--trace-out <path>`: Exports full `tracing` span tree as JSONL or Chrome Trace (`ui.perfetto.dev` compatible).
