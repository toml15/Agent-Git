# Repository Structure

<!-- ag:auto:start section="header" -->
Branch: `main` | Tracked files: `77`
<!-- ag:auto:end -->

<!-- ag:auto:start section="tree" -->
## Modular Structure Index (split above 40 files)

### Directory Tree
```text
.ag/
  config.toml
.github/
  ISSUE_TEMPLATE/
    bug_report.md
    feature_request.md
  workflows/
    ci.yml
.gitignore
AGENTS.md
CHANGELOG.md
CONTRIBUTING.md
Cargo.lock
Cargo.toml
DESIGN.md
LICENSE-APACHE
LICENSE-MIT
README.md
STRUCTURE.md
benches/
  ag_benchmarks.rs
  token_savings.rs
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
      phase3_daemon.rs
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
      shadow/
      store/
      verify/
  ag-daemon/
    Cargo.toml
    src/
      client.rs
      ipc.rs
      lib.rs
      server.rs
  ag-mcp/
    Cargo.toml
    src/
      lib.rs
      server.rs
      tools.rs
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
    .github.md
    benches.md
    crates-ag-cli.md
    crates-ag-core.md
    crates-ag-daemon.md
    crates-ag-mcp.md
    crates-ag-types.md
    docs.md
    root.md
    tests.md
rust-toolchain.toml
tests/
  multi_agent_e2e.rs
```

### Area Indexes
- [`docs/structure/.ag.md`](docs/structure/.ag.md) (1 files)
- [`docs/structure/.github.md`](docs/structure/.github.md) (3 files)
- [`docs/structure/benches.md`](docs/structure/benches.md) (2 files)
- [`docs/structure/crates-ag-cli.md`](docs/structure/crates-ag-cli.md) (10 files)
- [`docs/structure/crates-ag-core.md`](docs/structure/crates-ag-core.md) (14 files)
- [`docs/structure/crates-ag-daemon.md`](docs/structure/crates-ag-daemon.md) (5 files)
- [`docs/structure/crates-ag-mcp.md`](docs/structure/crates-ag-mcp.md) (4 files)
- [`docs/structure/crates-ag-types.md`](docs/structure/crates-ag-types.md) (7 files)
- [`docs/structure/docs.md`](docs/structure/docs.md) (17 files)
- [`docs/structure/root.md`](docs/structure/root.md) (13 files)
- [`docs/structure/tests.md`](docs/structure/tests.md) (1 files)

### Ignored File Groups
- `.ag/ (agent-git runtime)`: 1
- `target/`: 6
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
