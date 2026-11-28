# Efficiency, Resource & Token Budgets (`agent-git`)

Both **system efficiency** (RAM, latency, binary size) and **LLM token efficiency** are first-class engineering requirements. Every PR and milestone must respect the budgets and rules below.

---

## 1. Measurable Target Budgets

| Metric | Target Budget | Measurement Method |
| :--- | :--- | :--- |
| **Standalone Cold-Start** (`ag status`, `ag lease list`) | **< 10 ms** | `hyperfine` (warm FS cache, release build) |
| **Standalone Idle RAM** | **0 MB** | Process exits immediately |
| **Daemon Idle RAM** (4 connected agents) | **< 15 MB RSS** | `/usr/bin/time -v` or `/proc/<pid>/status` |
| **Pure CLI Binary Size** (`--no-default-features`) | **< 6 MB** | Release build (`strip = "symbols"`) |
| **All-in-One Binary Size** (`--all-features`) | **< 14 MB** | Release build (`strip = "symbols"`) |
| **Checkpoint Creation** (medium repo, < 50 changed files) | **< 40 ms** | Criterion benchmark in `benches/` |
| **SQLite Lease Check / Event Poll** | **< 2 ms** | Criterion benchmark in `benches/` |
| **Deterministic Repo Map (`ag map`)** (< 200 files, header scan) | **< 20 ms** | Criterion benchmark (< 60 ms with AST symbols) |
| **Token Reduction vs. Standard Git** (`--format compact` / MCP) | **>= 60% fewer output tokens** | Reproducible benchmark script in `benches/` |

---

## 2. Dependency Hygiene & Feature Discipline

### Allowed Core Crates (with strict feature limits)
- **`gix`** (gitoxide): Disable default features! Enable only local repo/index/worktree/diff capabilities. **NEVER** enable `blocking-network-client`, `async-network-client`, `http`, `curl`, or `ssh`.
- **`rusqlite`**: Use `features = ["bundled"]` for zero-dependency portability and minimal footprint. Avoid heavy ORMs (`diesel`, `sea-orm`).
- **`tokio`** (ONLY in `ag-daemon` and `ag-mcp`):
  - **FORBIDDEN:** `features = ["full"]`.
  - **ALLOWED:** `features = ["rt", "net", "sync", "time", "io-util", "signal"]`.
  - Use `tokio::runtime::Builder::new_current_thread()` for the daemon unless benchmarks prove multi-threaded contention. Single-threaded async saves several MB of thread stacks and eliminates lock contention.
- **`clap`**: Use `derive` only; avoid pulling regex-heavy validators if simple parsers suffice.
- **`serde` + `serde_json` + `toml`**: Standard serialization.
- **`tracing` + `tracing-subscriber`**: Enable `env-filter` and `json` only as needed.
- **`tree-sitter`** (ONLY behind `feature = "ast-leases"`): Load language grammars lazily on first parse of a file extension. Note: `@ag:role` / `@ag:gotcha` extraction in `ag map` MUST use a plain, zero-dependency line scanner over the first 30 lines of each file so it works across all languages and without `tree-sitter`.

### Forbidden Crates (Enforced in `deny.toml`)
- `openssl` / `openssl-sys` (no TLS needed for local IPC)
- `reqwest`, `hyper`, `actix-web`, `axum` (no HTTP server/client bloat)
- `git2` (prefer pure-Rust `gix` to avoid libgit2 C-build/linking weight unless explicitly approved via ADR)
- `anyhow` in library crates (use `thiserror` in `ag-types`/`ag-core`)

---

## 3. Memory, Allocation & Concurrency Rules
1. **Bounded Channels Only:** Every `tokio::sync::mpsc` and `tokio::sync::broadcast` channel MUST have an explicit capacity (e.g., `broadcast::channel(256)`). Unbounded channels are forbidden.
2. **Streaming & Pagination:** Never load the entire `events`, `checkpoints`, or `output_blobs` table into memory. Always enforce `LIMIT` and cursor (`since_seq`) parameters.
3. **Zero-Cost Disabled Features:**
   - If `config.features.shadow_merge == false`, do not spawn the shadow-merge worker task.
   - If `config.features.repo_map == false`, skip all map scans and promote hooks completely.
   - If `config.features.metrics_collection == false`, skip all metric `INSERT` statements completely.
   - If `config.observability.verbosity == "off"`, rely on `tracing` max-level short-circuiting so log arguments are never formatted.
4. **Daemon Client stays Synchronous:** `DaemonBackend` in `ag-cli` MUST use `std::os::unix::net::UnixStream` (blocking I/O with short timeouts) so CLI commands talking to the daemon do not initialize a `tokio` runtime on the client side.

---

## 4. SQLite Performance Tuning (`ag-core/src/store/`)
Every SQLite connection MUST execute these PRAGMAs immediately on open:
```sql
PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;
PRAGMA busy_timeout = 3000;
PRAGMA foreign_keys = ON;
PRAGMA temp_store = MEMORY;
PRAGMA cache_size = -<config.limits.sqlite_cache_kb>; -- negative = KiB, default -4096 (4 MB)
```
- Prepare and reuse statements (`prepare_cached`) inside hot loops.
- Wrap multi-row writes (e.g., claiming multiple file leases) in a single explicit transaction.
- Run `PRAGMA wal_checkpoint(PASSIVE)` and prune expired `output_blobs` during daemon idle housekeeping or `ag doctor --fix`.

---

## 5. Token Efficiency & Output Budget Rules
1. **Hard Output Budgets (`--max-tokens` / `limits.max_output_bytes`):**
   - Commands that can produce large outputs (`ag verify`, `ag diff`, `ag bus poll`, `ag map`) MUST enforce `max_output_bytes` (or `--max-tokens * 4` bytes) in `compact` and MCP modes (and whenever explicitly requested in `human`/`json` modes).
   - When an output exceeds the budget, deterministically persist the full text in SQLite (`output_blobs`), emit a bounded summary/tail, and attach `"truncated": true` plus `"full_ref": "out_<ulid>"`. The agent can inspect slices on demand via `ag output <ref_id> --offset <bytes> --limit <bytes>`.
2. **AST-Diff-Summaries First:**
   - When `ast-leases` is enabled, `ag diff --summary` and `checkpoint_create` return changed symbol names (`changed_symbols: ["fn parse_token", "struct Lease"]`) and file counts instead of dumping hundreds of raw diff lines. Raw hunks are fetched only when requested.
3. **Zero-LLM Deterministic Repo Maps:**
   - `ag map` updates trees, ignored-file counts, headers, imports, and `@ag:role`/`@ag:gotcha` annotations using 0 LLM tokens.
   - Above `repo_map.split_threshold_files`, `ag map --write` splits detailed indexes into modular sub-files (`docs/structure/<area>.md`) so agents only load the relevant slice.
4. **Lean MCP Schema:**
   - Keep the MCP tool surface strictly bounded (<= 9 focused tools) so per-turn tool schema overhead remains under ~1,000 tokens.
5. **Reproducible Token Benchmark:**
   - Maintain a benchmark in `benches/` comparing total tool-output bytes/tokens on an identical multi-step workflow using standard `git` vs. `ag --format compact` / MCP.

---

## 6. Release Build Profile (`Cargo.toml`)
```toml
[profile.release]
opt-level = 3
lto = "thin"
codegen-units = 1
strip = "symbols"
panic = "abort"
```
