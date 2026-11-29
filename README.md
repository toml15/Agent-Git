# `agent-git` (`ag`) — Agent-Native Git CLI & MCP Server in Rust

[![CI](https://github.com/toml15/Agent-Git/actions/workflows/ci.yml/badge.svg)](https://github.com/toml15/Agent-Git/actions/workflows/ci.yml)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](LICENSE-MIT)
[![Rust 1.89+](https://img.shields.io/badge/rust-1.89%2B-orange.svg)](rust-toolchain.toml)
[![Pure-CLI Binary: 4.46 MB](https://img.shields.io/badge/binary-4.46%20MB%20pure%20CLI-brightgreen.svg)](#measured-benchmarks)
[![Token Reduction: 88.5%](https://img.shields.io/badge/tokens--88.5%25%20vs%20raw%20git-success.svg)](#reproducible-token-savings-benchmark)
[![MCP Schema: 9 Tools](https://img.shields.io/badge/MCP-9%20tools%20%C2%B7%20~661%20tok-blueviolet.svg)](#quickstart-3-plug-and-play-mcp-server-ag-mcp-serve)

**`agent-git` (`ag`)** is a single-binary, **agent-native Git CLI and MCP server** written in Rust for autonomous coding agents and multi-agent coordination. It wraps any existing Git repository with **isolated Git worktrees**, instant in-process checkpoints, verification-gated promotion, **deterministic zero-LLM repository maps**, AST diff summaries, and **token-bounded outputs** — while staying 100% compatible with standard `git`.

---

## Why `agent-git`?

Standard Git was built for one human editing one checkout at a time. When parallel AI coding agents share a repository, they race on the working tree, burn thousands of context tokens on raw diffs and compiler logs, and collide on documentation merges.

### Standard Git vs. `agent-git` for AI Coding Agents

| Capability | Standard `git` | `agent-git` (`ag`) |
| :--- | :--- | :--- |
| **Parallel Agent Isolation** | Shared working tree & `.git/index.lock` contention | Linked Git worktrees (`.ag/worktrees/<id>/`) on `refs/ag/sessions/<id>` + deterministic `AG_PORT_BASE` slots |
| **Repository Orientation** | Ad-hoc `ls` / `find` / `grep` burning thousands of tokens | Deterministic zero-LLM `ag map` scanning `@ag:role`/`@ag:gotcha` headers + active leases in `< 20 ms` |
| **Diff & Verification Logs** | Raw unified diffs & 100 KB compiler traces flood LLM context | AST-first `ag diff --summary` + hard `--max-tokens` / `max_output_bytes` cap persisting full logs in SQLite (`output_blobs` -> `full_ref`) |
| **Multi-Agent Conflict Safety** | Conflicts discovered only at final merge time | Atomic SQLite file/symbol leases + in-memory `gix` 3-way shadow-merge auto-opening bounded `conflict_tickets` |
| **Architecture Doc Merges** | Parallel edits to `STRUCTURE.md` always conflict | `ag promote` regenerates `STRUCTURE.md` deterministically inside the promoted commit, preserving `<!-- ag:manual -->` blocks |
| **MCP Integration Overhead** | Wrapper servers often inject 5,000+ schema tokens/turn | Strictly **9 focused MCP tools** (`2,645 bytes` / `~661 tokens`) over pure `stdio` JSON-RPC 2.0 |
| **Runtime Footprint** | N/A | **4.46 MB** pure-CLI (0 MB idle RAM, ~2.8 ms cold-start) or **6.56 MB** all-in-one with optional daemon |

---

## Key Features

- **Dual-Mode Single Binary:** Runs 100% synchronously by default (`DirectBackend`, zero `tokio`, zero background process) and seamlessly connects to an optional single-threaded `tokio` daemon (`ag daemon start`) when live event push or background shadow-merging is desired.
- **In-Process Pure-Rust Git (`gix`):** Performs repo discovery, linked worktree setup, snapshot commits, rollbacks, 3-way `workspace_sync`, and shadow merges in-process — no `libgit2` C toolchain and no unchecked `git` subprocess shell-outs.
- **Token-First Observability:** Enforces strict `stdout` (data/JSON/MCP only) vs. `stderr` (`tracing` logs + `--timing`) separation, deterministic exit codes (`0`–`8`), `--max-tokens` truncation with lossless `ag output <ref_id>` retrieval, local analytics (`ag stats`, `ag analyze`), and `--trace-out` Chrome Trace / JSONL export.
- **Zero-Cost Compile-Time & Runtime Toggles:** Every optional subsystem (`daemon`, `mcp`, `repo-map`, `ast-leases`, `comms`, `shadow-merge`, `analyze`) can be stripped at compile time or disabled via 5-layer configuration provenance (`ag doctor --config`), allocating zero threads/sockets/tables and returning exit code `6` (`FEATURE_DISABLED`).

---

## Architecture

`ag` selects between `Backend::Direct` and `Backend::Daemon` via static enum dispatch (`mode.backend = "auto" | "standalone" | "daemon"`). Stopping the daemon transparently falls back to `DirectBackend` in `auto` mode.

```mermaid
flowchart LR
    CLI["ag CLI & MCP stdio (ag mcp serve)"] --> Dispatch{"Backend Enum Dispatch\n(auto | standalone | daemon)"}
    Dispatch -->|"Standalone / No daemon"| Direct["DirectBackend (100% sync)"]
    Dispatch -->|"Daemon running"| Client["DaemonBackend (sync UDS / Named Pipe)"]
    Client -->|"NDJSON JSON-RPC 2.0"| Daemon["ag-daemon (single-threaded tokio)\n+ broadcast bus + shadow-merge worker"]
    Daemon --> Direct
    Direct --> Core["ag-core (zero tokio)"]
    Core --> Gix["gix (in-process Git)\nworktrees, refs/ag/*, 3-way merge"]
    Core --> SQLite["SQLite WAL (.ag/state.db)\nsessions, leases, bus, tickets, output_blobs"]
    Core --> Map["ag map + tree-sitter AST\nSTRUCTURE.md + diff --summary"]
```

For architectural trade-offs and deliberate non-goals, read [`DESIGN.md`](DESIGN.md).

---

## Measured Benchmarks

All numbers below were measured on **Windows 11 x86_64** with **Rust 1.100.1** (`--release`: `opt-level = "s"`, `lto = true`, `codegen-units = 1`, `strip = "symbols"`, `panic = "abort"`):

### System Latency, Memory & Binary Size

| Metric | Target Budget | Measured | Reproducible Command |
| :--- | :--- | :--- | :--- |
| **Pure-CLI Binary Size** (`--no-default-features`) | `< 6 MB` | **4.463 MB** (`4,680,192 B`) | `cargo build --release --no-default-features -p ag-cli` |
| **All-in-One Binary Size** (`--all-features`) | `< 14 MB` | **6.558 MB** (`6,876,160 B`) | `cargo build --release --all-features -p ag-cli` |
| **Cold-Start (`discover + session_list`)** | `< 10 ms` | **2.82 ms** (`[2.69, 2.93] ms`) | `cargo bench --bench ag_benchmarks` |
| **Checkpoint Creation (`gix`, 30-file repo)** | `< 40 ms` | **38.03 ms** (`[36.60, 40.50] ms`) | `cargo bench --bench ag_benchmarks` |
| **Deterministic `ag map` (60 tracked files)** | `< 20 ms` | **19.65 ms** (`[19.41, 19.89] ms`) | `cargo bench --bench ag_benchmarks` |
| **SQLite Atomic Lease Claim + List** (fresh handle) | `< 10 ms` | **8.18 ms** (`[8.07, 8.29] ms`) | `cargo bench --bench ag_benchmarks` |
| **In-Memory Shadow-Merge (2 worktrees)** | `< 40 ms` | **23.11 ms** (`[22.85, 23.37] ms`) | `cargo bench --bench ag_benchmarks` |
| **Daemon Idle RAM** (5 active clients / 4 live streams) | `< 15 MB RSS` | **7.26 MB** Working Set (**1.62 MB** Private) | `ag daemon start` + 4x `ag bus poll --follow` |
| **MCP `tools/list` Schema Footprint** | `< 1,000 tok` | **~661 tok** (`2,645 B`, 9 tools) | `cargo bench --bench token_savings` |

### Reproducible Token-Savings Benchmark

Run `cargo bench --bench token_savings` to execute an identical 4-step coding-agent workflow on a 25-file Rust repository comparing Standard Git / raw verify logs vs. `ag` compact/MCP outputs (estimated at 4 bytes/token):

| Workflow Step | Standard Git (`bytes / ~tok`) | `ag` Compact/MCP (`bytes / ~tok`) | Reduction |
| :--- | ---: | ---: | ---: |
| 1. Repo Orientation (`ls-files` + headers vs. `ag map`) | `35,548 B` / `8,887 tok` | `4,511 B` / `1,128 tok` | **87.3%** |
| 2. Multi-File Diff (raw `git diff` vs. AST `diff --summary`) | `14,369 B` / `3,593 tok` | `1,172 B` / `293 tok` | **91.8%** |
| 3. Failing Verify Output (raw logs vs. tail + `full_ref`) | `13,975 B` / `3,494 tok` | `1,490 B` / `373 tok` | **89.3%** |
| 4. Status & Handoff (`git status/show` vs. `ag bus poll`) | `553 B` / `139 tok` | `240 B` / `60 tok` | **56.6%** |
| **TOTAL** | **`64,445 B` / `16,112 tok`** | **`7,413 B` / `1,854 tok`** | **88.5%** |

---

## Quickstart

### Build from Source

Requires Rust **1.89+** (`rust-version = "1.89"`).

```bash
# Full All-in-One binary (daemon, MCP, repo-map, AST leases, comms, shadow-merge, analyze)
cargo build --release --all-features -p ag-cli

# Minimal Pure-CLI synchronous binary (zero tokio, zero tree-sitter, 4.46 MB)
cargo build --release --no-default-features -p ag-cli
```

### Quickstart 1: Standalone Pure-CLI (Zero Daemon)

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
# Inspect log slices on demand or roll back instantly on failure:
ag output <full_ref> --offset 0 --limit 4096
ag checkpoint rollback <session_id> --seq 1

# 6. Promote verified changes cleanly onto main (regenerates STRUCTURE.md conflict-free)
ag promote <session_id> -m "feat: add refresh token validator"
```

### Quickstart 2: Multi-Agent Daemon & Live Handoff

```bash
# Start optional local coordination daemon (auto-shuts down after idle timeout)
ag daemon start

# Agent A claims a file/symbol, edits, checkpoints, and announces ContractReady
ag lease claim --session <sess_a> --files src/contract.rs --symbols ContractV2 --intent "upgrade schema"
ag checkpoint create <sess_a> -m "finalize ContractV2"
ag bus publish --session <sess_a> --topic ContractReady \
  --payload '{"symbol":"ContractV2"}' \
  --checkpoint-ref refs/ag/checkpoints/<sess_a>/0001

# Agent B streams live events and syncs Agent A's checkpoint via in-process 3-way merge
ag bus poll --follow --topics ContractReady,ConflictAlert
ag session sync <sess_b> --from refs/ag/checkpoints/<sess_a>/0001

# Check cross-worktree conflicts manually (or let the daemon run it automatically)
ag check-conflicts
ag ticket list
```

### Quickstart 3: Plug-and-Play MCP Server (`ag mcp serve`)

Add `ag` to Claude Code, Cursor, Windsurf, or any MCP-compatible client:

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

`ag mcp serve` speaks newline-delimited JSON-RPC 2.0 on `stdin`/`stdout` (zero log leakage to `stdout`; zero `tokio` dependency) and exposes strictly **9 token-optimized tools** (`2,645 bytes` / `~661 tokens`):

| MCP Tool | Purpose |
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

## Feature Toggles & Customisation

Configuration resolves across 5 deterministic layers (`Default -> ~/.config/ag/config.toml -> .ag/config.toml -> AG_* env -> CLI flags`). Inspect active values and provenance with `ag doctor --config --format json`.

| Subsystem | Cargo Feature | Runtime Toggle (`.ag/config.toml`) | Zero-Cost When Disabled |
| :--- | :--- | :--- | :--- |
| Worktrees / Checkpoints / Verify | *(always on)* | `features.worktrees`, `features.checkpoints`, `features.verify_gate` | Returns exit code `6` (or bypasses gate when `verify_gate = false`) |
| Deterministic Repo Map | `repo-map` | `features.repo_map` | Zero scans, zero promote/verify hooks |
| AST Leases & Diff Summaries | `ast-leases` | `features.ast_leases` | `tree-sitter` excluded or grammar never loaded |
| Event Bus & Conflict Tickets | `comms` | `features.comms` | No bus/ticket writes; returns exit code `6` |
| Shadow-Merge Conflict Detection | `shadow-merge` | `features.shadow_merge` | No background worker spawned; returns exit code `6` |
| Local Telemetry & Analysis | `analyze` | `features.metrics_collection` | Zero SQLite metric inserts |
| Coordination Daemon | `daemon` | `mode.backend = "standalone"` | `tokio` excluded (`--no-default-features`) or never initialized |
| MCP stdio Server | `mcp` | *(compile-time)* | `ag-mcp` excluded; `ag mcp serve` exits `6` |

---

## Documentation

- [`DESIGN.md`](DESIGN.md) — Architectural trade-offs, invariants, and known limitations
- [`STRUCTURE.md`](STRUCTURE.md) — Auto-generated modular repository map (dogfooded via `ag map --write`)
- [`CONTRIBUTING.md`](CONTRIBUTING.md) — Development workflow, feature matrix, and verification gate
- [`CHANGELOG.md`](CHANGELOG.md) — Release history (`v0.1.0`)
- [`AGENTS.md`](AGENTS.md) — Coding-agent operating manual and anti-drift rules
- Detailed Specifications: [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) · [`docs/EFFICIENCY.md`](docs/EFFICIENCY.md) · [`docs/CONFIG_AND_TOGGLES.md`](docs/CONFIG_AND_TOGGLES.md) · [`docs/OBSERVABILITY.md`](docs/OBSERVABILITY.md) · [`docs/DATA_AND_PROTOCOL.md`](docs/DATA_AND_PROTOCOL.md) · [`docs/ROADMAP_AND_DOD.md`](docs/ROADMAP_AND_DOD.md)

---

## License

Dual-licensed under [**MIT**](LICENSE-MIT) or [**Apache-2.0**](LICENSE-APACHE) at your option.
