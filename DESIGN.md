# `agent-git` (`ag`) — Engineering Design Document

## 1. Problem Statement: Why Standard Git Breaks for Parallel Coding Agents

Git was designed for human developers working sequentially on one branch per checkout, reading diffs visually, and resolving merge conflicts interactively. When autonomous coding agents use standard Git directly, five structural failure modes emerge immediately:

1. **Shared Working-Tree & Index Contention:** Two agents editing the same checkout clobber each other's uncommitted buffers, race on `.git/index.lock`, and collide on dev-server TCP ports.
2. **Context-Window Blowout:** Standard Git commands (`git diff`, `git log -p`) and raw build/test runners (`cargo test`, `pytest`) dump tens of kilobytes of unstructured text directly into an LLM's context window, crowding out reasoning capacity and inflating token costs.
3. **Expensive Repository Orientation:** Without a structured index, every new agent session burns thousands of tokens running `ls`, `find`, `grep`, and reading file headers just to learn where responsibilities and invariants live.
4. **Late Conflict Discovery & Doc Thrash:** Agents only discover overlapping edits at final merge time — and if agents update shared architecture docs (`STRUCTURE.md`) in parallel worktrees, every second promotion triggers a guaranteed merge conflict.
5. **Unverified Mutations:** Standard Git has no native concept of a verification gate tying test execution logs to an atomic snapshot before code reaches the target branch.

`agent-git` solves these problems as an **additive, Git-compatible coordination layer** stored under `.ag/` (automatically excluded via `.git/info/exclude`) and hidden Git namespaces (`refs/ag/sessions/*`, `refs/ag/checkpoints/*`). Every promoted result is a completely ordinary Git commit.

---

## 2. Core Architectural Trade-offs

### 2.1 Single All-in-One Binary with Dual-Mode Static Dispatch
Rather than shipping separate CLI/server binaries or forcing users to run an always-on daemon for single-agent tasks, `ag` compiles into a single binary with a static enum dispatch (`Backend::Direct(DirectBackend)` vs. `Backend::Daemon(DaemonBackend)`):

- **Trade-off:** We avoid `Box<dyn CoordBackend>` on hot paths and keep `ag-types`, `ag-core`, and `ag-mcp` **100% synchronous** (verified in CI via `cargo tree` asserting zero `tokio` in `ag-core`, `ag-types`, `ag-mcp`, and `--no-default-features`).
- **Payoff:** Standalone CLI commands (`ag session list`, `ag map`, `ag checkpoint`) exit immediately with **0 MB idle RAM** and **~2.8 ms** core discovery latency. When multi-agent coordination is needed, `ag daemon start` activates live event streaming (`bus poll --follow`) and background shadow-merge checks; stopping the daemon falls back transparently to `DirectBackend` in `mode.backend = "auto"`.

### 2.2 Single-Threaded `tokio` Daemon + Synchronous IPC Client
The optional daemon (`ag-daemon`) runs strictly on `tokio::runtime::Builder::new_current_thread()` using only minimal `tokio` features (`rt`, `net`, `sync`, `time`, `io-util`, `signal` — no `macros`, no `full`). On the CLI client side, `DaemonBackend` uses blocking `std::os::unix::net::UnixStream` (Unix) or blocking Named Pipe I/O (Windows) with a 50 ms connect timeout.

- **Trade-off:** Single-threaded async sacrifices theoretical multi-core request parallelism inside the daemon.
- **Payoff:** Local agent coordination traffic is I/O- and SQLite-bound, not CPU-bound. A single-threaded runtime eliminates multi-MB thread-stack overhead (**7.26 MB working set / 1.62 MB private memory** with 5 active clients), avoids `Send`/`Sync` lock complexity, and guarantees CLI invocations never spin up an async executor on the client side.

### 2.3 Pure-Rust `gix` (gitoxide) Over `libgit2` / Shell-Outs
All repository discovery, ref resolution, tree flattening, snapshot commit creation, worktree materialization, 3-way shadow merges, and `workspace_sync` merges run in-process via `gix` with `default-features = false, features = ["index", "revision"]`.

- **Trade-off:** `gix` requires explicit low-level tree/index construction instead of high-level porcelain shortcuts.
- **Payoff:** Zero C toolchain / `libgit2` / `openssl` build dependencies, zero network client bloat (enforced by `deny.toml`), sub-40ms checkpoint creation, and zero subprocess spawn latency on Windows and Linux.

### 2.4 Bounded Token Outputs via SQLite `output_blobs`
All CLI compact/JSON and MCP outputs enforce `limits.max_output_bytes` (or `--max-tokens * 4`). When output exceeds the budget — most commonly on failing `ag verify` runs — `ag` persists the full payload in SQLite's `output_blobs` table (with TTL pruning) and emits a compact summary plus `"truncated": true` and `"full_ref": "out_<ulid>"`.

- **Trade-off:** Inspecting the middle of a massive compiler trace requires a second explicit call (`ag output <ref_id> --offset ... --limit ...`).
- **Payoff:** Agents never lose their context window to 100 KB of repetitive compiler output, yielding **88.5% overall token reduction** on the reproducible benchmark (`benches/token_savings.rs`) while retaining lossless on-demand inspection.

### 2.5 Deterministic Zero-LLM Repo Maps Without Hash Drift
`ag map` extracts `@ag:role` and `@ag:gotcha` annotations using a plain, language-agnostic line scanner over the first 30 lines of each tracked file (no `tree-sitter` required for headers, optional AST symbols when `ast-leases` is enabled).

- **Critical Invariant:** `STRUCTURE.md` deliberately omits the current Git `HEAD` commit hash from the committed markdown file (while still returning `head` in JSON/compact/MCP responses). Embedding a commit SHA inside a tracked file creates a self-referential hash paradox where committing `STRUCTURE.md` immediately invalidates `ag map --check`.
- **Conflict-Free Promotion:** When `repo_map.auto_update_on_promote = true`, `ag promote` regenerates `STRUCTURE.md` (and modular `docs/structure/<area>.md` split files above `split_threshold_files`) deterministically inside the promoted commit tree while preserving `<!-- ag:manual:start --> ... <!-- ag:manual:end -->` sections verbatim.

### 2.6 Lean 9-Tool MCP Surface
MCP clients re-inject every tool's JSON schema into the system prompt on every turn. Exposing 40+ Git-like tools wastes thousands of tokens before the agent writes a single line of code. `ag-mcp` restricts its surface to **9 orthogonal tools** (`2,645 bytes` / `~661` estimated tokens), verified automatically by unit tests and `benches/token_savings.rs`.

### 2.7 Strict `stdout`/`stderr` Separation & Zero-Cost Toggles
`stdout` carries exclusively structured command results or MCP JSON-RPC frames; every `tracing` log line and `--timing` breakdown goes exclusively to `stderr`. Compile-time Cargo features and runtime `.ag/config.toml` toggles ensure disabled subsystems allocate nothing and return exit code `6` (`FEATURE_DISABLED`).

---

## 3. Known Limitations & Deliberate Non-Goals

1. **Local-Only Coordination (No Built-In Network / Remote Git Client):** `ag` intentionally forbids HTTP/SSH/TLS crates (`deny.toml`) and manages local multi-agent workspaces only. Pushing promoted commits to GitHub/GitLab remains standard `git push`.
2. **Advisory Leases by Default:** `ag lease claim` emits contextual overlap warnings (including the peer's session ID and stated intent) rather than hard-blocking edits unless `--strict` is explicitly passed. Hard locks frequently deadlock autonomous agents when a peer stalls; advisory leases plus TTL expiry and background shadow-merge alerts give a safer default.
3. **AST Language Coverage:** Behind `feature = "ast-leases"`, `tree-sitter-rust` is bundled out-of-the-box for symbol-level lease validation and `ag diff --summary`. Non-Rust extensions gracefully degrade to file-level diff stats and language-agnostic `@ag:role` header extraction until additional grammars are registered.
4. **Line-Level 3-Way Merge Semantics:** Both `shadow_merge` and `workspace_sync` perform deterministic in-memory 3-way blob merges. Two agents editing disjoint regions of the same file merge cleanly, while overlapping hunks are reported as conflicts and routed into bounded `conflict_tickets` (`conflict_ticket_max_rounds = 2`) for resolution rather than attempting speculative LLM auto-merges.
5. **Cross-Platform IPC & Filesystem Differences:** Unix uses `.ag/daemon.sock` (`UnixStream`), while Windows uses a deterministic per-repo Named Pipe (`\\.\pipe\ag-<hash>`) paired with an OS-enforced advisory lock file (`.ag/daemon.lock` via Rust 1.89 `File::try_lock()`). NTFS metadata latency is higher than Linux tmpfs/ext4, so release benchmarks on Linux will typically measure faster than the Windows baselines reported in `README.md`.
6. **Single-Host Concurrency Scale:** SQLite WAL with `busy_timeout = 3000` and a single-threaded daemon is tuned for **2–16 concurrent local coding agents** on a developer workstation or CI runner — not distributed multi-machine swarms.
