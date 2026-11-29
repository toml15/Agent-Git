# Changelog

All notable changes to `agent-git` (`ag`) are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.1.0] - 2026-11-29

### Added
- **Single-Binary Dual-Mode Architecture:** Pure synchronous standalone CLI (`DirectBackend`) with optional single-threaded `tokio` coordination daemon (`DaemonBackend` over Unix Domain Socket / Windows Named Pipe) and seamless `auto` fallback.
- **Isolated Agent Sessions & Checkpoints:** `ag session start|list|discard|sync` creating linked Git worktrees (`.ag/worktrees/<id>/`) on `refs/ag/sessions/<id>` with deterministic `AG_PORT_BASE` slots; in-process `gix` snapshots (`ag checkpoint create|list|rollback`) under `refs/ag/checkpoints/<id>/<seq>`.
- **Verification Gate & Bounded Output Blobs:** `ag verify` executing configured commands inside session worktrees, persisting full logs in SQLite WAL `output_blobs`, and returning compact `stderr_tail` + `full_ref` (inspectable via `ag output <ref_id>`); verification-gated `ag promote`.
- **Deterministic Zero-LLM Repo Map (`feature = "repo-map"`):** `ag map [--write] [--check] [--format human|json|compact]` scanning `@ag:role`/`@ag:gotcha` headers, grouping ignored files, preserving `<!-- ag:manual -->` blocks, splitting modular indexes above `split_threshold_files`, and regenerating `STRUCTURE.md` conflict-free during `ag promote`.
- **Multi-Agent Leases, AST Diffs, Event Bus & Shadow-Merge:** Atomic SQLite leases (`ag lease`), lazy `tree-sitter` Rust symbol extraction & `ag diff --summary` (`feature = "ast-leases"`), pull & live `--follow` event bus + bounded conflict tickets (`feature = "comms"`), and in-memory 3-way shadow-merge conflict prediction (`feature = "shadow-merge"`).
- **Observability & Provenance:** 5-layer configuration provenance (`ag doctor --config`), strict `stdout`/`stderr` separation, deterministic exit codes (`0`–`8`), local analytics (`ag stats`, `ag analyze`), and Chrome Trace / JSONL `--trace-out` export.
- **Lean MCP Server (`feature = "mcp"`):** `ag mcp serve` over pure `stdio` JSON-RPC 2.0 exposing 9 token-optimized tools (`2,645 bytes` / `~661 tokens` total schema).
- **Benchmarks & E2E Verification:** Criterion latency benchmarks (`benches/ag_benchmarks.rs`), reproducible Token-Savings Benchmark (`benches/token_savings.rs` measuring 88.5% token reduction), multi-agent daemon+MCP E2E test (`tests/multi_agent_e2e.rs`), and Linux/Windows GitHub Actions CI.
