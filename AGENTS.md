# AGENTS.md — Coding Agent Operating Manual (`agent-git` / `ag`)

> **Single Source of Truth.** Read this file at the start of every session. Load only the specific `docs/*.md` files required for your current task.

## 1. Project Mission
Build **`agent-git`** (CLI binary: **`ag`**), an **agent-native, Git-compatible version control layer** in Rust.
- **All-in-One Single Binary, Dual-Mode:** Runs as a zero-overhead, synchronous standalone CLI by default (`DirectBackend`), and optionally connects to a local Rust coordination daemon (`DaemonBackend`) for live multi-agent communication and background shadow-merging.
- **Three Primary Optimization Axes:**
  1. **System Efficiency:** Minimal RAM, sub-10ms cold start, small release binary, zero cost for disabled features.
  2. **Token Efficiency:** Bounded outputs (`--max-tokens` / `max_output_bytes`), AST-first diff summaries, and zero-LLM deterministic repository maps (`ag map`).
  3. **Customisation & Observability:** Every subsystem is toggleable at compile-time and runtime, with granular verbosity (`-q` to `-vvv`, `AG_LOG`) and built-in diagnostics (`doctor`, `stats`, `analyze`).

---

## 2. Documentation Routing Table
Load only what you need for the active milestone:

| Task Area | Read First |
| :--- | :--- |
| Crate boundaries, `CoordBackend`, worktree layout, `ag map` engine | `docs/ARCHITECTURE.md` |
| Memory/latency/token budgets, crate features, SQLite tuning | `docs/EFFICIENCY.md` |
| Cargo feature flags, `config.toml`, `[repo_map]`, env/CLI precedence, no-op rules | `docs/CONFIG_AND_TOGGLES.md` |
| `stdout`/`stderr` contract, truncation refs, `tracing`, exit codes, `doctor`/`stats`/`analyze` | `docs/OBSERVABILITY.md` |
| SQLite schema, Git refs (`refs/ag/*`), UDS JSON-RPC, MCP tools (incl. `repo_map`) | `docs/DATA_AND_PROTOCOL.md` |
| Current milestone, task breakdown, Definition of Done | `docs/ROADMAP_AND_DOD.md` |

---

## 3. Repository Structure & Annotation Workflow (`STRUCTURE.md` / `ag map`)
- **Read First:** Once `STRUCTURE.md` exists (generated from Phase 2 onward via dogfooding), read `STRUCTURE.md` (or run `ag map --format compact`) BEFORE searching the repository across multiple files.
- **Code Header Annotations:** Every new Rust source file (`.rs`) SHOULD include concise top-of-file annotations within the first 30 lines so `ag map` can extract architectural context deterministically:
  ```rust
  //! @ag:role One-line responsibility of this module.
  //! @ag:gotcha Optional critical invariant or pitfall for agents.
  ```
- **Conflict-Free Updates:** NEVER manually edit content between `<!-- ag:auto:start -->` and `<!-- ag:auto:end -->` in `STRUCTURE.md` — `ag map --write` (and `ag promote`) regenerates those sections deterministically. Only update domain-specific end-to-end flows inside `<!-- ag:manual:start -->` ... `<!-- ag:manual:end -->` when a business/system flow changes.

---

## 4. Hard Non-Negotiable Rules (Anti-Drift)
1. **Strict Sync Core:** `ag-types` and `ag-core` MUST NEVER depend on `tokio`, `async-trait`, or any async runtime.
2. **No Fat Features:** NEVER use `features = ["full"]` on `tokio` or any other crate. Every added dependency must comply with `docs/EFFICIENCY.md` and `deny.toml`.
3. **Stream Purity:** `stdout` is strictly for command output (human or JSON). NEVER write logs, debug prints, or `println!` diagnostics to `stdout`; all logs go to `stderr` via `tracing`.
4. **Static Dispatch on Hot Paths:** Prefer `enum` dispatch (`Backend::Direct` / `Backend::Daemon`) over `Box<dyn Trait>` where feasible.
5. **No Unchecked Git Shell-Outs:** Do not shell out to `git` for `status`, `diff`, `rev-parse`, or ref lookups when `gix` (gitoxide) can perform them in-process. Shell-outs are only allowed for user-configured verification commands (tests/linters) or explicitly documented worktree edge cases.
6. **Zero-Cost Disabled Features:** Disabled subsystems must not spawn threads, open sockets, create unused tables, or allocate caches.
7. **Bounded Token-Safe Outputs:** Respect `limits.max_output_bytes` and `--max-tokens` on all compact/JSON/MCP outputs. Persist full logs/diffs in SQLite (`output_blobs`) and return compact pointers (`full_ref`) instead of flooding agent context.
8. **Vertical Slices Only:** Implement one complete, tested milestone from `docs/ROADMAP_AND_DOD.md` at a time. Never leave half-wired stubs across multiple phases.
9. **No `unwrap()` / `expect()` in Library Code:** Use typed errors (`ag_types::AgError`) in `ag-core`, `ag-daemon`, and `ag-mcp`. `unwrap()` is only permitted in unit tests.

---

## 5. Mandatory Verification Gate (Before Every Commit / Milestone Completion)
A task is **NOT complete** until all of the following pass cleanly:

```bash
# 1. Pure synchronous CLI build (must compile WITHOUT tokio/daemon/mcp)
cargo check --no-default-features

# 2. Full All-in-One build & test suite
cargo test --all-targets --all-features

# 3. Strict lints (warnings are errors)
cargo clippy --all-targets --all-features -- -D warnings
cargo clippy --all-targets --no-default-features -- -D warnings

# 4. Formatting check
cargo fmt --all -- --check
```

If `cargo-deny` is installed, also run:
```bash
cargo deny check
```

---

## 6. Git & Commit Hygiene
- Use Conventional Commits: `feat(core): ...`, `fix(daemon): ...`, `perf(store): ...`, `docs: ...`, `test(cli): ...`.
- Keep diffs focused on the current milestone. Update `docs/ROADMAP_AND_DOD.md` checkboxes only when all acceptance tests pass.
