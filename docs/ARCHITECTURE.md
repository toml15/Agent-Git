# Architecture Specification (`agent-git`)

## 1. Design Philosophy
`agent-git` (`ag`) is a **thin, agent-native coordination, context, and safety layer on top of real Git**.
- Standard `.git` remains the Single Source of Truth for branches, remotes, CI/CD, and human code reviews.
- All speculative agent work happens in isolated **Git Worktrees** tracked under `.ag/` and namespaced refs (`refs/ag/*`).
- Nothing lands on a human branch until it passes an explicit **Verification Gate** and is promoted (`ag promote`).
- **Deterministic Repo Context (`ag map`):** Eliminates redundant multi-file exploration and manual `STRUCTURE.md` merge conflicts by regenerating structural documentation directly from Git, `.gitignore`, code header annotations (`@ag:role`, `@ag:gotcha`), and optional AST imports.

---

## 2. Cargo Workspace & Dependency DAG
Dependencies MUST strictly flow downward. Circular dependencies are forbidden.

```text
                ┌──────────────────────────────┐
                │            ag-cli            │  Single All-in-One Binary
                │  (clap, tracing-subscriber)  │  Feature-gated optional crates
                └──────┬───────┬────────┬──────┘
                       │       │        │
        [optional]     │       │        │     [optional]
      ┌────────────────┘       │        └────────────────┐
      ▼                        ▼                         ▼
┌───────────┐           ┌─────────────┐            ┌───────────┐
│ ag-daemon │           │   ag-core   │            │  ag-mcp   │
│ (tokio,   │──────────▶│  (100% sync │◀───────────│ (MCP JSON │
│  UDS IPC) │           │  gix, sqlite│            │  adapter) │
└─────┬─────┘           └──────┬──────┘            └─────┬─────┘
      │                        │                         │
      └────────────────────────┼─────────────────────────┘
                               ▼
                        ┌─────────────┐
                        │  ag-types   │  Pure data, errors, config,
                        │ (serde only)│  events, protocol, output budgets
                        └─────────────┘
```

### Crate Responsibilities
- **`ag-types`**: Zero heavy deps. Holds `Config`, `AgError` + exit codes, `Session`, `Checkpoint`, `Lease`, `BusEvent`, `ConflictTicket`, `RepoMap`, `OutputBudget`, `TruncatedOutput`, `RpcRequest`/`RpcResponse`, and `CommandOutput` envelopes.
- **`ag-core`**: 100% synchronous domain engine.
  - `backend.rs`: Defines `CoordBackend` trait and `DirectBackend` implementation.
  - `git/`: `gix`-based repository inspection, worktree lifecycle, cheap checkpoint creation (`refs/ag/checkpoints/*`), AST-aware diff summaries, and promote/squash to regular Git commits.
  - `store/`: SQLite (WAL mode) persistence for sessions, intents, leases, event log, `output_blobs` (full logs/diffs for truncated outputs), and local telemetry metrics.
  - `verify/`: Executes configured verification commands (tests, linters, policy checks, optional repo-map drift check) inside a session worktree with captured exit codes and timing.
  - `map/` (`feature = "repo-map"`): Deterministic repository structure mapper (`ag map`). Scans tracked/ignored files via `gix`, extracts language-agnostic `@ag:role` / `@ag:gotcha` header comments (first 30 lines), optionally pulls public symbols/imports when `ast-leases` is enabled, renders `STRUCTURE.md` preserving `<!-- ag:manual -->` blocks, and overlays active leases/sessions for live agent queries.
  - `ast/` (`feature = "ast-leases"`): `tree-sitter` symbol extraction for function/struct-level lease overlap detection and AST-first diff summaries.
  - `shadow/` (`feature = "shadow-merge"`): In-memory tree comparison and conflict prediction across active worktrees.
  - `analytics/` (`feature = "analyze"`): Aggregates latency, conflict hotspots, rollback rates, and measured token-savings estimates.
- **`ag-daemon`** (`feature = "daemon"`): Optional background hub.
  - Runs on a lightweight `tokio` (`current_thread`) runtime.
  - Listens on `.ag/daemon.sock` (Unix Domain Socket; named pipe fallback on Windows).
  - Wraps `DirectBackend` internally, adding live `tokio::sync::broadcast` event push, real-time lease collision alerts, background shadow-merge worker, and idle auto-shutdown.
  - Exposes `DaemonBackend` (a thin synchronous IPC client used by `ag-cli` so the CLI fast-path never spins up a `tokio` runtime).
- **`ag-mcp`** (`feature = "mcp"`): Model Context Protocol adapter over `stdio` or UDS, delegating every tool call to `CoordBackend` with strict token-budget enforcement.
- **`ag-cli`**: Argument parsing (`clap`), config resolution, logging setup, backend selection, output truncation/budgeting, and formatted rendering.

---

## 3. Dual-Mode Execution (`DirectBackend` vs. `DaemonBackend`)

The CLI uses static enum dispatch:
```rust
pub enum Backend {
    Direct(DirectBackend),
    #[cfg(feature = "daemon")]
    Daemon(DaemonBackend),
}
```

### Mode Selection Algorithm (`main.rs`)
1. Resolve effective `config.mode.backend`:
   - `"standalone"` (or `--standalone` flag): Always instantiate `Backend::Direct`. Never touch sockets.
   - `"daemon"` (or `--daemon` flag): Connect to `.ag/daemon.sock`. If unavailable and `auto_spawn_daemon = true`, spawn `ag __daemon-internal` and wait up to 500ms for socket readiness; otherwise return `AgError::DaemonUnavailable`.
   - `"auto"` (default): Perform a non-blocking connect probe (< 2ms timeout) to `.ag/daemon.sock`.
     - If socket responds -> `Backend::Daemon`.
     - If socket does not exist or refuses -> silently fall back to `Backend::Direct`.
2. **Graceful Degradation:** Even without the daemon, `ag bus publish`, `ag bus poll`, `ag lease claim`, and `ag map` continue to work atomically via SQLite WAL (pull-based instead of live push).

---

## 4. Parallel Worktree Isolation & Conflict-Free `STRUCTURE.md`
When creating a session (`ag session start --agent <name> --intent "<goal>"`):
1. Create a Git worktree at `.ag/worktrees/<session-id>/` on a detached/ephemeral ref `refs/ag/sessions/<session-id>`.
2. Assign deterministic per-session environment variables to prevent parallel build/port collisions:
   - `AG_SESSION_ID=<session-id>`
   - `AG_PORT_BASE=<base_port + slot * 100>` (e.g. slot 0 -> 10000, slot 1 -> 10100)
   - Optional isolated build cache path (e.g. `CARGO_TARGET_DIR` override when configured).
3. Register `.ag/` in `.git/info/exclude` during `ag init` so the host repo stays clean without modifying the user's `.gitignore`.
4. **Conflict-Free Structure Documentation:**
   - Agents working in parallel worktrees do **not** edit auto-generated sections of `STRUCTURE.md`, eliminating structural merge conflicts across concurrent branches.
   - Instead, agents annotate new/modified source files locally with `@ag:role` and `@ag:gotcha`.
   - When `ag promote` merges a verified session onto the target branch and `repo_map.auto_update_on_promote = true`, `ag-core::map` deterministically regenerates the `<!-- ag:auto:start --> ... <!-- ag:auto:end -->` blocks in `STRUCTURE.md` (and splits modular sub-files if file count exceeds `split_threshold_files`) in the same clean commit.
   - Manual architectural/domain flows inside `<!-- ag:manual:start --> ... <!-- ag:manual:end -->` are always preserved verbatim.

---

## 5. On-Disk Runtime Layout (`.ag/`)
```text
.ag/
├── config.toml                # Repo-level overrides (optional)
├── state.db                   # SQLite WAL database
├── state.db-wal / -shm        # SQLite WAL sidecar files
├── daemon.sock                # Present only while daemon is active
├── daemon.pid                 # PID + advisory flock to prevent double-start
├── worktrees/
│   └── <session-id>/          # Isolated Git worktrees
└── traces/                    # Optional exported JSONL / Chrome traces
```
