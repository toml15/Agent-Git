# Configuration & Feature Toggle System (`agent-git`)

Every major capability in `agent-git` MUST be controllable independently at **Compile-Time** (for minimal binaries) and **Runtime** (for full customisation in the All-in-One binary).

---

## 1. Layer A: Compile-Time Cargo Feature Flags (`ag-cli/Cargo.toml`)

```toml
[features]
default = ["daemon", "comms", "mcp", "ast-leases", "shadow-merge", "analyze", "repo-map"]
daemon = ["dep:ag-daemon"]
comms = ["ag-core/comms"]
mcp = ["dep:ag-mcp"]
ast-leases = ["ag-core/ast-leases"]
shadow-merge = ["ag-core/shadow-merge"]
analyze = ["ag-core/analyze"]
repo-map = ["ag-core/repo-map"]
```

| Feature Flag | Default | Effect When Disabled (`--no-default-features`) |
| :--- | :--- | :--- |
| `daemon` | On | Drops `ag-daemon` & `tokio`; pure synchronous CLI binary |
| `comms` | On | Removes `ag bus` subcommands and event-bus dispatch |
| `mcp` | On | Removes `ag mcp serve` subcommand and MCP adapter |
| `ast-leases` | On | Drops `tree-sitter`; leases & diffs operate purely on file paths |
| `shadow-merge` | On | Removes speculative conflict detection engine |
| `analyze` | On | Removes `ag stats` and `ag analyze` aggregation logic |
| `repo-map` | On | Removes `ag map` generator, `@ag:role` scanner, and promote map hook |

**Compile-Time Guardrail:** Every combination of `--no-default-features` and `--all-features` MUST compile without dead-code warnings.

---

## 2. Layer B: Runtime Configuration Precedence

Configuration values are resolved in strict ascending priority (later overrides earlier):
1. **Compiled Defaults** (`Config::default()` in `ag-types/src/config.rs`)
2. **Global User Config** (`$XDG_CONFIG_HOME/ag/config.toml` or `~/.config/ag/config.toml`)
3. **Repository Config** (`<repo-root>/.ag/config.toml`)
4. **Environment Variables** (`AG_*`, double underscore `__` for nesting, e.g., `AG_FEATURES__COMMS=false`, `AG_REPO_MAP__VERIFY_MODE=strict`)
5. **CLI Flags** (e.g., `--standalone`, `--no-comms`, `--no-repo-map`, `--max-tokens 1200`, `--format json`, `-vv`, `--timing`)

The config loader MUST track the **provenance** (`Default | GlobalFile | RepoFile | Env | CliFlag`) of every resolved field so `ag doctor --config` can display exactly why a setting has its current value.

---

## 3. Complete Runtime Schema (`.ag/config.toml`)

```toml
[mode]
backend = "auto"               # "auto" | "standalone" | "daemon"
auto_spawn_daemon = false      # true = spawn daemon automatically when mode="daemon" or needed
daemon_idle_timeout_s = 900    # Auto-shutdown daemon after N seconds idle (0 = never)
socket_connect_timeout_ms = 50 # Fast probe timeout in "auto" mode

[features]
worktrees = true               # Manage isolated Git worktrees per session
checkpoints = true             # Speculative checkpoint creation under refs/ag/*
verify_gate = true             # Require verification checks before promote
leases = true                  # File-level intent leases
ast_leases = false             # Symbol-level leases & AST diff summaries via tree-sitter (opt-in)
comms = false                  # Agent-to-agent event bus & conflict tickets (opt-in)
shadow_merge = false           # Speculative cross-worktree conflict checks (opt-in)
repo_map = true                # Deterministic STRUCTURE.md / compact repo map generator
metrics_collection = true      # Record local command latency & token stats in SQLite

[repo_map]
output_path = "STRUCTURE.md"   # Target path for generated structure doc
auto_update_on_promote = true  # Regenerate deterministically on promote (avoids worktree conflicts)
verify_mode = "warn"           # "off" | "warn" | "strict" (drift/annotation check during ag verify)
require_annotations = false    # true = flag tracked source files missing @ag:role
max_depth = 4                  # Max directory tree depth in rendered map
split_threshold_files = 40     # Auto-split into modular sub-files above N tracked files
include_ast_symbols = false    # Include public AST symbols when ast_leases is enabled

[verify]
commands = []                  # e.g. ["cargo test --quiet", "cargo clippy -- -D warnings"]
timeout_s = 300                # Max runtime per verification command
fail_fast = true               # Stop at first failing check

[limits]
max_active_worktrees = 8
max_event_retention_days = 7
sqlite_cache_kb = 4096
conflict_ticket_max_rounds = 2
broadcast_channel_capacity = 256
max_output_bytes = 8192        # Hard cap for compact/MCP outputs (0 = unlimited)
verify_log_tail_lines = 40     # Max failure log lines returned inline before pointer ref

[observability]
verbosity = "warn"             # "off" | "error" | "warn" | "info" | "debug" | "trace"
format = "human"               # "human" | "json" | "jsonl" | "compact"
timing = false                 # Print phase timings to stderr / JSON metadata
trace_export = "off"           # "off" | "jsonl" | "chrome-trace"
trace_dir = ".ag/traces"
```

---

## 4. Mandatory No-Op & Disabled-Feature Contract

When a feature is disabled (either at compile-time or runtime):
1. **Explicit User Invocation of Disabled Subcommand** (e.g., running `ag bus publish` while `features.comms = false`, or `ag map` while `features.repo_map = false`):
   - MUST NOT panic or crash.
   - MUST return `AgError::FeatureDisabled { feature, reason: DisabledReason::RuntimeConfig | DisabledReason::CompileTime, hint }`.
   - Exit code MUST be `6` (`FEATURE_DISABLED`).
2. **Implicit / Secondary Hook** (e.g., `ag promote` checks `features.repo_map && repo_map.auto_update_on_promote`; `ag checkpoint create` checks `shadow_merge` and `metrics_collection`):
   - If disabled, silently skip the hook with zero allocations and emit a single `tracing::trace!(feature = "...", "skipped disabled hook")`.
3. **Graceful Downgrade:**
   - `ast_leases = false` while `leases = true` -> leases operate at file-path granularity; `ag diff --summary` falls back to file-level stats; `ag map` skips AST symbols while still extracting `@ag:role` / `@ag:gotcha`.
