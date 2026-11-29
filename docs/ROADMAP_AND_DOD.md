# Development Roadmap & Definition of Done (`agent-git`)

Implement strictly **one phase at a time** as a vertical, fully tested slice. Do not start Phase `N+1` until every DoD item in Phase `N` passes.

---

## Phase 0: Workspace Foundation, Config & Observability Skeleton
**Goal:** Buildable workspace, zero-overhead config/toggle engine, output budgeting, logging, and `ag doctor` skeleton.
- [x] Create all workspace crates (`ag-types`, `ag-core`, `ag-daemon`, `ag-mcp`, `ag-cli`) with minimal feature-gated `Cargo.toml` manifests (including `repo-map`).
- [x] Implement `Config` with full 5-layer precedence (`Default -> Global -> Repo -> Env -> CLI`), `[repo_map]` settings, `max_output_bytes`, and provenance tracking.
- [x] Implement `AgError` with deterministic exit codes (`0`..`8`) and `FeatureDisabled` contract.
- [x] Implement `stdout`/`stderr` stream separation, `--format human|json|compact`, `--max-tokens` / `--max-output-bytes` truncation wrapper, `-q`/`-v`/`-vv`/`-vvv`, `AG_LOG`, and `--timing`.
- [x] Implement `ag init` (creates `.ag/`, SQLite WAL DB + migrations incl. `output_blobs`, `.git/info/exclude` entry) and `ag doctor --config`.
- **DoD:** `cargo check --no-default-features` and `cargo test --all-features` pass; `ag doctor --config --format json` outputs valid JSON with zero log lines on `stdout`.

---

## Phase 1: Pure-CLI Core (Worktrees, Checkpoints, Verify Gate, Promote)
**Goal:** A genuinely useful, standalone agent-native Git CLI with zero daemon required.
- [x] Implement `CoordBackend` trait + `DirectBackend` in `ag-core`.
- [x] `ag session start|list|discard`: Isolated Git worktrees under `.ag/worktrees/<id>/` + deterministic `AG_PORT_BASE`.
- [x] `ag checkpoint create|list|rollback`: Fast `gix`-backed snapshots under `refs/ag/checkpoints/<id>/<seq>` with intent metadata in SQLite.
- [x] `ag verify`: Executes configured `verify.commands` inside the session worktree, persists full logs into `output_blobs`, and returns bounded `stderr_tail` + `full_ref` (retrievable via `ag output <ref_id>`).
- [x] `ag promote`: Enforces verification gate (unless `verify_gate = false`), squashes/applies clean commit onto target branch, cleans up worktree.
- [x] Integration tests covering a full lifecycle: `init -> session start -> edit -> checkpoint -> verify (fail) -> rollback -> edit -> verify (pass) -> promote`.
- **DoD:** Cold-start for `ag session list` < 10 ms (release build); pure-CLI binary (`--no-default-features`) < 6 MB.

---

## Phase 2: Deterministic Repo Map (`ag map`), Leases, Pull-Comms & Analysis
**Goal:** Conflict-free repo context, multi-agent safety, and deep observability even without a daemon.
- [x] `feature = "repo-map"`: Implement `ag map` (`--write`, `--check`, `--format compact`) scanning `gix` HEAD/tree, grouped ignored files, and language-agnostic `@ag:role`/`@ag:gotcha` headers (first 30 lines), preserving `<!-- ag:manual -->` blocks and supporting modular file splitting above `split_threshold_files`.
- [x] Hook `ag map` into `ag promote` (`auto_update_on_promote = true`) for conflict-free regeneration and into `ag verify` (`verify_mode = "off" | "warn" | "strict"`).
- [x] **Dogfooding:** Add `@ag:role` comments to `agent-git`'s own crates and run `ag map --write` to generate `STRUCTURE.md` for Phases 3 & 4.
- [x] `ag lease claim|release|list`: Atomic SQLite file-level leases with TTL and contextual overlap warnings; overlay active leases onto `ag map --format compact`.
- [x] `feature = "ast-leases"`: `tree-sitter` symbol extraction for function/struct-level lease checks and `ag diff --summary` (AST-first changed symbol list).
- [x] `feature = "comms"`: Pull-based `ag bus publish` / `ag bus poll --since <seq>` + `ag ticket` conflict tickets backed by SQLite WAL.
- [x] `feature = "analyze"`: Local telemetry recording (`output_bytes` vs. `raw_est_bytes`) + `ag stats` (incl. token savings) and `ag analyze [session-id]`.
- [x] `--trace-out <path>`: Export Chrome Trace / JSONL spans.
- **DoD:** `ag map` runs in < 20 ms on the repo; two concurrent CLI processes claiming the same file/symbol receive deterministic overlap metadata; disabling `comms` or `repo-map` returns exit code `6` (`FEATURE_DISABLED`).

---

## Phase 3: Optional Rust Daemon, Live Push & Shadow-Merging
**Goal:** Real-time multi-agent coordination with automatic background conflict detection.
- [ ] `ag-daemon`: Single-threaded `tokio` server on `.ag/daemon.sock` with PID flock and idle auto-shutdown (`daemon_idle_timeout_s`).
- [ ] `DaemonBackend`: Synchronous UDS NDJSON JSON-RPC client inside `ag-cli` (no `tokio` runtime spun up on CLI side).
- [ ] Auto-detect switching in `ag-cli` (`auto` | `standalone` | `daemon`) + `ag daemon start|stop|status`.
- [ ] Live `tokio::sync::broadcast` event push (`ag bus poll --follow`) and real-time lease collision alerts.
- [ ] `feature = "shadow-merge"`: Background worker running in-memory tree merge checks across active worktrees on every checkpoint, auto-opening `conflict_tickets` on overlap.
- **DoD:** Daemon idle RSS < 15 MB with 4 connected clients; stopping the daemon seamlessly falls back to `DirectBackend` in `auto` mode.

---

## Phase 4: MCP Server, Benchmarks & GitHub Portfolio Polish
**Goal:** Plug-and-play integration with external coding agents + undeniable portfolio evidence.
- [ ] `ag-mcp`: `ag mcp serve` exposing all 9 token-optimized MCP tools (including `repo_map`) over `stdio`.
- [ ] `benches/`: Criterion benchmarks for cold-start, checkpoint creation, `ag map`, lease check, and shadow-merge, PLUS a reproducible **Token-Savings Benchmark** comparing Standard Git vs. `ag`.
- [ ] `tests/multi_agent_e2e.rs`: Automated simulation of 2 parallel agents working on the same repo (map load + handoff + conflict detection + rollback + conflict-free `STRUCTURE.md` update on promote).
- [ ] `README.md` + `DESIGN.md`: Clear architecture diagram, measured latency/RAM/token benchmark numbers, and reproducible demo script.
- **DoD:** All CI checks green (`--no-default-features`, `--all-features`, `clippy -D warnings`, `cargo deny check`).
