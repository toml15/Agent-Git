# Contributing to `agent-git` (`ag`)

Thank you for your interest in contributing to `agent-git`. Read [`AGENTS.md`](AGENTS.md) and [`STRUCTURE.md`](STRUCTURE.md) before making changes.

## Prerequisites
- Rust **1.89+** (`rust-toolchain.toml` pins stable with `clippy` and `rustfmt`)
- Git 2.30+

## Architectural Guardrails
1. **Sync Core:** `ag-types`, `ag-core`, and `ag-mcp` MUST NOT depend on `tokio` or any async runtime.
2. **Minimal Features Only:** Never add `features = ["full"]` or forbidden crates listed in [`deny.toml`](deny.toml).
3. **Stream Purity:** `stdout` is strictly for command/JSON/MCP output; all logs and diagnostics go to `stderr` via `tracing`.
4. **Module Annotations:** Add concise `//! @ag:role ...` (and `//! @ag:gotcha ...` when relevant) headers within the first 30 lines of every new `.rs` file so `ag map` stays informative.
5. **No Manual Auto-Map Edits:** Never hand-edit between `<!-- ag:auto:start -->` and `<!-- ag:auto:end -->` in `STRUCTURE.md` — run `cargo run -- map --write` instead.

## Feature Matrix
| Build Profile | Command |
| :--- | :--- |
| Minimal Pure-CLI (zero `tokio`, zero `tree-sitter`) | `cargo build --no-default-features` |
| Full All-in-One Binary | `cargo build --all-features` |
| Selective Features | `cargo build --no-default-features --features "repo-map,mcp"` |

## Mandatory Verification Gate
Before opening a pull request, ensure every check passes locally:

```bash
cargo check --no-default-features
cargo test --all-targets --all-features
cargo clippy --all-targets --all-features -- -D warnings
cargo clippy --all-targets --no-default-features -- -D warnings
cargo fmt --all -- --check
cargo run -- map --check
```

If you have `cargo-deny` installed, also run `cargo deny check`.

## Commit Messages
Use [Conventional Commits](https://www.conventionalcommits.org/): `feat(core): ...`, `fix(daemon): ...`, `perf(map): ...`, `docs: ...`, `test(cli): ...`.
