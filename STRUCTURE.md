# Repository Structure

<!-- ag:auto:start section="header" -->
Branch: `main` | Commit: `4f6159f` | Tracked files: `55`
<!-- ag:auto:end -->

<!-- ag:auto:start section="tree" -->
## Modular Structure Index (split above 40 files)

### Directory Tree
```text
.ag/
  config.toml
.gitignore
AGENTS.md
Cargo.lock
Cargo.toml
STRUCTURE.md
crates/
  ag-cli/
    Cargo.toml
    src/
      backend.rs
      cli.rs
      logging.rs
      main.rs
      render.rs
    tests/
      phase0_cli.rs
      phase1_lifecycle.rs
      phase2_features.rs
  ag-core/
    Cargo.toml
    src/
      analytics/
      ast/
      backend.rs
      doctor.rs
      git/
      lib.rs
      map/
      output_budget.rs
      repo.rs
      store/
      verify/
  ag-daemon/
    Cargo.toml
    src/
      lib.rs
  ag-mcp/
    Cargo.toml
    src/
      lib.rs
  ag-types/
    Cargo.toml
    src/
      config.rs
      domain.rs
      error.rs
      lib.rs
      output.rs
      protocol.rs
deny.toml
docs/
  ARCHITECTURE.md
  CONFIG_AND_TOGGLES.md
  DATA_AND_PROTOCOL.md
  EFFICIENCY.md
  OBSERVABILITY.md
  ROADMAP_AND_DOD.md
  structure/
    .ag.md
    crates-ag-cli.md
    crates-ag-core.md
    crates-ag-daemon.md
    crates-ag-mcp.md
    crates-ag-types.md
    docs.md
    root.md
rust-toolchain.toml
```

### Area Indexes
- [`docs/structure/.ag.md`](docs/structure/.ag.md) (1 files)
- [`docs/structure/crates-ag-cli.md`](docs/structure/crates-ag-cli.md) (9 files)
- [`docs/structure/crates-ag-core.md`](docs/structure/crates-ag-core.md) (13 files)
- [`docs/structure/crates-ag-daemon.md`](docs/structure/crates-ag-daemon.md) (2 files)
- [`docs/structure/crates-ag-mcp.md`](docs/structure/crates-ag-mcp.md) (2 files)
- [`docs/structure/crates-ag-types.md`](docs/structure/crates-ag-types.md) (7 files)
- [`docs/structure/docs.md`](docs/structure/docs.md) (14 files)
- [`docs/structure/root.md`](docs/structure/root.md) (7 files)

### Ignored File Groups
- `.ag/ (agent-git runtime)`: 1
- `target/`: 5
<!-- ag:auto:end -->

<!-- ag:manual:start section="flows" -->
## Core End-to-End Flows

1. **Isolated Agent Session Lifecycle:**
   `ag init` -> `ag session start --agent <id> --intent "<goal>"` (creates linked worktree under `.ag/worktrees/<id>/` on `refs/ag/sessions/<id>` with deterministic `AG_PORT_BASE`) -> edit files -> `ag checkpoint create` -> `ag verify` (persists full log in SQLite `output_blobs`, returns bounded `stderr_tail` + `full_ref`) -> `ag checkpoint rollback` on failure -> `ag promote` (enforces verify gate, squashes clean commit onto target branch, regenerates `STRUCTURE.md` conflict-free, cleans worktree).
2. **Deterministic Context & Multi-Agent Safety:**
   `ag map --format compact` (loads repo layout, `@ag:role`/`@ag:gotcha` headers, ignored groups, and active SQLite leases with 0 LLM tokens) -> `ag lease claim` (atomic SQLite `IMMEDIATE` transaction with overlap warnings or `--strict` exit `4`) -> `ag diff --summary` (lazy `tree-sitter` AST changed-symbol list) -> `ag bus publish` / `ag bus poll --since <seq>` + `ag ticket open|reply|resolve` (bounded rounds with auto-escalation).
3. **Observability & Token Budgeting:**
   Strict `stdout` (data/JSON) vs `stderr` (`tracing` logs + `--timing`) separation, `--max-tokens`/`max_output_bytes` JSON-safe truncation with `ag output <ref_id>`, local telemetry (`ag stats`, `ag analyze`), and `--trace-out <path>` JSONL/Chrome Trace span export.
<!-- ag:manual:end -->
