# Area Structure: `crates-ag-core`

<!-- ag:auto:start section="area" -->
- `crates/ag-core/Cargo.toml`
- `crates/ag-core/src/analytics/mod.rs` — Local telemetry aggregation (`ag stats`), token-savings calculation, and session post-mortem (`ag analyze`). *(gotcha: Read-only over SQLite `metrics`, `sessions`, `checkpoints`, `leases`, `events`, and `conflict_tickets`.)*
- `crates/ag-core/src/ast/mod.rs` — Lazy tree-sitter AST symbol extraction for symbol-level leases, AST diff summaries, and optional map symbols. *(gotcha: Falls back cleanly to empty symbol lists when `ast-leases` is disabled or for non-Rust file extensions.)*
- `crates/ag-core/src/backend.rs` — `CoordBackend` trait and synchronous `DirectBackend` orchestrating sessions, checkpoints, maps, leases, comms, verify, promote, and analytics. *(gotcha: Must stay 100% synchronous and enforce compile-time + runtime feature gates (`FeatureDisabled` exit code 6).)*
- `crates/ag-core/src/doctor.rs` — System health diagnostics (`ag doctor [--config] [--fix]`) across Git, SQLite, worktrees, and config. *(gotcha: `ag doctor --config` must return a valid report even before `ag init` or outside a Git repo.)*
- `crates/ag-core/src/git/mod.rs` — Pure-Rust gix engine for linked worktrees, checkpoint snapshots, rollbacks, diffs, and branch promotion. *(gotcha: Zero `git` shell-outs; all ODB, tree, commit, index, and ref mutations run in-process via gix.)*
- `crates/ag-core/src/lib.rs` — Synchronous domain engine for agent-git: Git discovery, SQLite WAL store, output budgeting, and diagnostics. *(gotcha: Must remain 100% synchronous; NEVER depend on tokio or any async runtime.)*
- `crates/ag-core/src/map/mod.rs` — Deterministic repository structure mapper (`ag map`), `@ag:role`/`@ag:gotcha` scanner, and drift checker. *(gotcha: All stored/rendered paths must be normalized to POSIX `/` and `<!-- ag:manual -->` blocks preserved verbatim.)*
- `crates/ag-core/src/output_budget.rs` — Output budget enforcement that persists overflowing payloads into SQLite `output_blobs`. *(gotcha: When DB is unavailable (uninitialized repo), still truncates safely with `full_ref = None`.)*
- `crates/ag-core/src/repo.rs` — Pure-Rust gix repository discovery, .git/info/exclude management, and `ag init` workflow. *(gotcha: Never shell out to `git` for repo discovery; use gix in-process and never mutate user .gitignore.)*
- `crates/ag-core/src/shadow/mod.rs` — Synchronous in-memory 3-way shadow-merge conflict predictor across active session worktrees. *(gotcha: Pure in-memory gix/ODB comparison — never mutates refs, worktrees, or commits on disk.)*
- `crates/ag-core/src/store/migrations.rs` — Versioned SQLite DDL migrations implementing the canonical schema in `docs/DATA_AND_PROTOCOL.md`. *(gotcha: Migrations run inside an explicit transaction and must remain strictly idempotent.)*
- `crates/ag-core/src/store/mod.rs` — SQLite WAL storage layer, PRAGMA tuning, `output_blobs` persistence, and DB diagnostics. *(gotcha: Every connection must execute all 6 WAL/cache PRAGMAs immediately on open.)*
- `crates/ag-core/src/verify/mod.rs` — Synchronous verification command runner executing user commands inside isolated session worktrees. *(gotcha: Persists full stdout/stderr into SQLite `output_blobs` and returns bounded `stderr_tail` + `full_ref`.)*
<!-- ag:auto:end -->
