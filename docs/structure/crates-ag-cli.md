# Area Structure: `crates-ag-cli`

<!-- ag:auto:start section="area" -->
- `crates/ag-cli/Cargo.toml`
- `crates/ag-cli/src/backend.rs` — Static enum dispatch selecting `DirectBackend` or synchronous `DaemonBackend` with auto-detect and auto-spawn. *(gotcha: Never introduce `Box<dyn CoordBackend>` or initialize a `tokio` runtime on CLI client paths.)*
- `crates/ag-cli/src/cli.rs` — Clap CLI argument definitions, global verbosity/budget/toggle flags, and config override mapping. *(gotcha: Global flags must be marked `global = true` so agents can place them before or after subcommands.)*
- `crates/ag-cli/src/logging.rs` — Strict stderr-only tracing subscriber initialization honoring `-q`/`-v`, `AG_LOG`, `NO_COLOR`, and `--trace-out`. *(gotcha: NEVER attach stdout as a writer here; all log output must go exclusively to stderr.)*
- `crates/ag-cli/src/main.rs` — Entry point for the single all-in-one `ag` binary with pure sync fast-path, dual-mode daemon dispatch, telemetry, and trace export. *(gotcha: Never spin up a tokio runtime in normal CLI client commands; only `__daemon-internal` initializes `tokio`.)*
- `crates/ag-cli/src/render.rs` — Stream-pure stdout renderer, token-budget truncation wrapper, and stderr timing emitter. *(gotcha: Never emit raw truncated JSON fragments; truncated JSON/compact output must remain valid JSON.)*
- `crates/ag-cli/tests/phase0_cli.rs` — End-to-end Phase 0 CLI integration tests verifying init, doctor, stream purity, truncation, and exit codes. *(gotcha: Tests execute the real `ag` binary against isolated temporary Git repositories.)*
- `crates/ag-cli/tests/phase1_lifecycle.rs` — Phase 1 end-to-end lifecycle integration tests covering worktrees, checkpoints, verify, output, and promote. *(gotcha: Exercises the real `ag` CLI binary against isolated temporary Git repositories with real commits.)*
- `crates/ag-cli/tests/phase2_features.rs` — Phase 2 integration tests covering repo-map, concurrent leases, AST diff, pull-comms, tickets, stats, analyze, and trace export. *(gotcha: Executes real `ag` CLI processes (including concurrent OS processes) against isolated temporary Git repos.)*
- `crates/ag-cli/tests/phase3_daemon.rs` — Phase 3 end-to-end integration tests verifying daemon lifecycle, auto-detect fallback, live push, and background shadow-merge. *(gotcha: Always shuts down spawned daemons cleanly via RAII guard so background processes never leak on failure.)*
<!-- ag:auto:end -->
