# `agent-git` (`ag`)

> **An agent-native, Git-compatible version control and multi-agent coordination layer in Rust.**

`agent-git` compiles to a **single, all-in-one binary (`ag`)** that sits cleanly on top of any standard Git repository. It gives autonomous coding agents isolated worktrees, instant checkpoints and rollbacks, verification-gated promotion, deterministic zero-LLM repository maps (`STRUCTURE.md`), token-bounded outputs, and optional real-time multi-agent coordination — while remaining 100% compatible with regular `git`.

---

## Why `agent-git`?

| Pain Point in Standard Git for Coding Agents | How `ag` Solves It |
| :--- | :--- |
| Parallel agents corrupt a shared working tree and index | Isolated linked Git worktrees (`.ag/worktrees/<id>/`) on `refs/ag/sessions/<id>` + deterministic `AG_PORT_BASE` slots |
| Blind repo exploration burns thousands of input tokens | Deterministic zero-LLM `ag map` scanning `@ag:role` / `@ag:gotcha` headers + active leases in `< 20 ms` |
| Verbose `git diff` and `cargo test` logs flood context windows | AST-first `ag diff --summary` + hard `--max-tokens` / `max_output_bytes` cap storing full logs in SQLite (`output_blobs` -> `full_ref`) |
| Parallel agents overwrite each other's changes silently | Atomic SQLite WAL file/symbol leases + in-memory `gix` 3-way shadow-merge checks auto-opening bounded `conflict_tickets` |
| Agents constantly collide on `STRUCTURE.md` / architecture docs | `ag promote` regenerates `STRUCTURE.md` deterministically inside the promoted commit while preserving `<!-- ag:manual -->` blocks |
| Bloated MCP servers add 5,000+ tokens of tool schemas per turn | Strictly **9 focused MCP tools** (`2,645 bytes` / `~661 tokens`) over pure `stdio` JSON-RPC 2.0 |

---

## Architecture

`ag` uses **dual-mode static enum dispatch** (`Backend::Direct` vs. `Backend::Daemon`):
- **Standalone Mode (Default):** Zero background processes, zero `tokio` runtime initialized, sub-10ms cold start, 0 MB idle RAM.
- **Daemon Mode (Optional):** Single-threaded `tokio` daemon (`ag daemon start`) over Unix Domain Socket (`.ag/daemon.sock`) or Windows Named Pipe for live `bus poll --follow` push events and background shadow-merge conflict detection. Stopping the daemon seamlessly falls back to `DirectBackend` in `mode.backend = "auto"`.

```mermaid
flowchart LR
    CLI["ag CLI / MCP stdio (ag mcp serve)"] --> Dispatch{"Backend Enum Dispatch\n(auto | standalone | daemon)"}
    Dispatch -->|"No daemon / standalone"| Direct["DirectBackend (100% sync)"]
    Dispatch -->|"Daemon active"| Client["DaemonBackend (sync UDS / Named Pipe)"]
    Client -->|"NDJSON JSON-RPC 2.0"| Daemon["ag-daemon (single-threaded tokio)\n+ broadcast bus + shadow-merge worker"]
    Daemon --> Direct
    Direct --> Core["ag-core (zero tokio)"]
    Core --> Gix["gix (in-process Git)\nworktrees, refs/ag/*, 3-way merge"]
    Core --> SQLite["SQLite WAL (.ag/state.db)\nsessions, leases, bus, tickets, output_blobs"]
    Core --> Map["ag map + tree-sitter AST\nSTRUCTURE.md + diff --summary"]
```

For architectural trade-offs and known limitations, see [`DESIGN.md`](DESIGN.md) and the auto-generated [`STRUCTURE.md`](STRUCTURE.md).

---

## Installation

Requires Rust **1.89+** (`rust-version = "1.89"`).

```bash
# Full All-in-One binary (daemon, MCP, repo-map, AST leases, comms, shadow-merge, analyze)
cargo build --release --all-features -p ag-cli

# Minimal Pure-CLI synchronous binary (zero tokio, zero tree-sitter, < 4.5 MB)
cargo build --release --no-default-features -p ag-cli
```

---

## Quickstart 1: Pure-CLI Standalone (Zero Daemon)

```bash
# 1. Initialize agent-git in any existing Git repo (adds .ag/ to .git/info/exclude)
ag init
ag doctor --config

# 2. Generate a deterministic repository map (0 LLM tokens)
ag map --write

# 3. Start an isolated agent session worktree
ag session start --agent coder-1 --intent "implement token refresh" --format compact
# -> returns session_id, worktree_path, and deterministic AG_PORT_BASE (10000, 10100, ...)

# 4. Edit files inside the session worktree, inspect AST summary, and snapshot
ag diff <session_id> --summary --format compact
ag checkpoint create <session_id> -m "add refresh token validator"

# 5. Run configured verification commands (full log stored in output_blobs -> full_ref)
ag verify <session_id> --format compact
# If a check fails, inspect log slices on demand or roll back instantly:
ag output <full_ref> --offset 0 --limit 4096
ag checkpoint rollback <session_id> --seq 1

# 6. Promote verified changes cleanly onto main (regenerates STRUCTURE.md conflict-free)
ag promote <session_id> -m "feat: add refresh token validator"
```

---

## Quickstart 2: Multi-Agent Coordination (Daemon + Live Handoff)

```bash
# Start optional local coordination daemon (auto-shuts down after idle timeout)
ag daemon start

# Agent A claims a file/symbol, edits, checkpoints, and announces ContractReady
ag lease claim --session <sess_a> --files src/contract.rs --symbols ContractV2 --intent "upgrade schema"
ag checkpoint create <sess_a> -m "finalize ContractV2"
ag bus publish --session <sess_a> --topic ContractReady \
  --payload '{"symbol":"ContractV2"}' \
  --checkpoint-ref refs/ag/checkpoints/<sess_a>/0001

# Agent B streams live events and syncs Agent A's checkpoint directly via in-process 3-way merge
ag bus poll --follow --topics ContractReady,ConflictAlert
ag session sync <sess_b> --from refs/ag/checkpoints/<sess_a>/0001

# Check cross-worktree conflicts manually at any time (or let the daemon run it automatically)
ag check-conflicts
ag ticket list
```

---

## Quickstart 3: Plug-and-Play MCP Server (`ag mcp serve`)

Add `ag` to your MCP client (Claude Code, Cursor, Windsurf, etc.):

```json
{
  "mcpServers": {
    "agent-git": {
      "command": "ag",
      "args": ["--repo", "/path/to/your/repo", "mcp", "serve"]
    }
  }
}
```

`ag mcp serve` communicates strictly over newline-delimited JSON-RPC 2.0 on `stdin`/`stdout` (all diagnostics go to `stderr`) and exposes **9 token-optimized tools** (`2,645 bytes` / `~661` estimated tokens total):

| Tool | Purpose |
| :--- | :--- |
| `repo_map` | Deterministic file tree, `@ag:role`/`@ag:gotcha` annotations, ignored counts, and active lease overlay |
| `session_start` | Create an isolated linked worktree + deterministic `AG_PORT_BASE` (optional inline map) |
| `workspace_claim` | Atomic SQLite file/symbol lease claim with contextual peer overlap warnings |
| `checkpoint_create` | Fast in-process `gix` snapshot returning AST `changed_symbols` and `shadow_conflicts` |
| `verify_run` | Execute configured verification suite returning bounded `stderr_tail` + `full_ref` blob pointer |
| `bus_publish` | Publish structured coordination events (`ContractReady`, `Blocked`, etc.) with optional `checkpoint_ref` |
| `bus_poll` | Cursor-based (`since_seq`) topic-filtered event retrieval |
| `workspace_sync` | In-process 3-way merge of a peer's checkpoint into the active session worktree |
| `session_promote` | Verification-gated promotion onto the target branch with conflict-free `STRUCTURE.md` regeneration |

---

## Feature-Toggle Matrix & Provenance

Every subsystem is toggleable at **compile time** (Cargo features) and **runtime** (5-layer precedence: `Default -> ~/.config/ag/config.toml -> .ag/config.toml -> AG_* env -> CLI flags`). Disabled subsystems consume zero threads, sockets, caches, or tables and return deterministic exit code **`6` (`FEATURE_DISABLED`)**.

| Subsystem | Cargo Feature | Runtime Toggle (`.ag/config.toml`) | Zero-Cost When Disabled |
| :--- | :--- | :--- | :--- |
| Core Worktrees / Checkpoints / Verify | *(always on)* | `features.worktrees`, `features.checkpoints`, `features.verify_gate` | Returns exit code `6` (or skips gate when `verify_gate = false`) |
| Deterministic Repo Map | `repo-map` | `features.repo_map` | Zero scans, zero promote/verify hooks |
| AST Leases & Diff Summaries | `ast-leases` | `features.ast_leases` | `tree-sitter` excluded from binary or grammar never loaded |
| Event Bus & Conflict Tickets | `comms` | `features.comms` | No bus/ticket writes; returns exit code `6` |
| Shadow-Merge Conflict Detection | `shadow-merge` | `features.shadow_merge` | No background worker spawned; returns exit code `6` |
| Local Telemetry & Analysis | `analyze` | `features.metrics_collection` | Zero SQLite metric inserts |
| Coordination Daemon | `daemon` | `mode.backend = "standalone"` | `tokio` excluded (`--no-default-features`) or never initialized |
| MCP stdio Server | `mcp` | *(compile-time)* | `ag-mcp` excluded; `ag mcp serve` exits `6` |

Inspect active settings and their exact 5-layer provenance at any time:

```bash
ag doctor --config --format json
```

---

## Measured Benchmarks

All numbers below were measured on **Windows 11 x86_64** with **Rust 1.100.1** (`--release` profile: `opt-level = "s"`, `lto = true`, `codegen-units = 1`, `strip = "symbols"`, `panic = "abort"`):

### System Latency, Memory & Binary Size

| Metric | Target Budget | Measured | Reproducible Command |
| :--- | :--- | :--- | :--- |
| **Pure-CLI Binary Size** (`--no-default-features`) | `< 6 MB` | **4.463 MB** (`4,680,192 B`) | `cargo build --release --no-default-features -p ag-cli` |
| **All-in-One Binary Size** (`--all-features`) | `< 14 MB` | **6.557 MB** (`6,875,648 B`) | `cargo build --release --all-features -p ag-cli` |
| **Cold-Start (`discover + session_list`)** | `< 10 ms` | **2.82 ms** (`[2.69, 2.93] ms`) | `cargo bench --bench ag_benchmarks` |
| **Checkpoint Creation (`gix`, 30-file repo)** | `< 40 ms` | **38.03 ms** (`[36.60, 40.50] ms`) | `cargo bench --bench ag_benchmarks` |
| **Deterministic `ag map` (60 tracked files)** | `< 20 ms` | **19.65 ms** (`[19.41, 19.89] ms`) | `cargo bench --bench ag_benchmarks` |
| **SQLite Atomic Lease Claim + List** (fresh handle) | `< 10 ms` | **8.18 ms** (`[8.07, 8.29] ms`) | `cargo bench --bench ag_benchmarks` |
| **In-Memory Shadow-Merge (2 worktrees)** | `< 40 ms` | **23.11 ms** (`[22.85, 23.37] ms`) | `cargo bench --bench ag_benchmarks` |
| **Daemon Idle RAM** (5 active clients / 4 live streams) | `< 15 MB RSS` | **7.26 MB** Working Set (**1.62 MB** Private) | `ag daemon start` + 4x `ag bus poll --follow` |
| **MCP `tools/list` Schema Footprint** | `< 1,000 tok` | **~661 tok** (`2,645 B`, 9 tools) | `cargo bench --bench token_savings` |

### Reproducible Token-Savings Benchmark (`cargo bench --bench token_savings`)

Identical 4-step workflow on a 25-file Rust repository comparing Standard Git / raw logs vs. `ag` compact/MCP outputs (estimated at 4 bytes/token):

| Workflow Step | Standard Git (`bytes / ~tok`) | `ag` Compact/MCP (`bytes / ~tok`) | Reduction |
| :--- | ---: | ---: | ---: |
| 1. Repo Orientation (`ls-files` + headers vs. `ag map`) | `35,548 B` / `8,887 tok` | `4,511 B` / `1,128 tok` | **87.3%** |
| 2. Multi-File Diff (raw `git diff` vs. AST `diff --summary`) | `14,369 B` / `3,593 tok` | `1,172 B` / `293 tok` | **91.8%** |
| 3. Failing Verify Output (raw logs vs. tail + `full_ref`) | `13,975 B` / `3,494 tok` | `1,490 B` / `373 tok` | **89.3%** |
| 4. Status & Handoff (`git status/show` vs. `ag bus poll`) | `553 B` / `139 tok` | `240 B` / `60 tok` | **56.6%** |
| **TOTAL** | **`64,445 B` / `16,112 tok`** | **`7,413 B` / `1,854 tok`** | **88.5%** |

---

## Development & Verification

```bash
# Pure synchronous CLI build (zero tokio/daemon/mcp)
cargo check --no-default-features

# Full test suite (unit + integration + multi-agent E2E + benchmark smoke)
cargo test --all-targets --all-features

# Strict Clippy lints across both build profiles
cargo clippy --all-targets --all-features -- -D warnings
cargo clippy --all-targets --no-default-features -- -D warnings

# Formatting & benchmarks
cargo fmt --all -- --check
cargo bench --bench token_savings
cargo bench --bench ag_benchmarks
```

---

## License

Dual-licensed under **MIT** or **Apache-2.0** at your option.
