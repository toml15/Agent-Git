# Area Structure: `crates-ag-types`

<!-- ag:auto:start section="area" -->
- `crates/ag-types/Cargo.toml`
- `crates/ag-types/src/config.rs` — 5-layer runtime configuration schema, loader, and per-field provenance tracker. *(gotcha: Precedence is strictly `Default` -> `GlobalFile` -> `RepoFile` -> `Env` (`AG_*`) -> `CliFlag`.)*
- `crates/ag-types/src/domain.rs` — Core domain entities shared across storage, backend, CLI, daemon, and MCP layers. *(gotcha: All timestamps use Unix epoch milliseconds (i64); IDs use prefixed ULID strings.)*
- `crates/ag-types/src/error.rs` — Typed error taxonomy, disabled-feature contract, and deterministic exit codes (0..=8). *(gotcha: Exit code mappings are a stable external contract for agents; never renumber variants.)*
- `crates/ag-types/src/lib.rs` — Pure synchronous data model, configuration, error, protocol, and output-budget types. *(gotcha: Must stay 100% synchronous with zero heavy or async dependencies (no tokio, gix, rusqlite).)*
- `crates/ag-types/src/output.rs` — Token-bounded output envelopes, UTF-8 safe byte truncation, and phase timing structs. *(gotcha: Truncation must always cut on valid UTF-8 char boundaries and never corrupt JSON envelopes.)*
- `crates/ag-types/src/protocol.rs` — JSON-RPC 2.0 NDJSON IPC message types for optional daemon communication. *(gotcha: Framing over UDS/pipes is strictly newline-delimited UTF-8 JSON (`\n`-terminated).)*
<!-- ag:auto:end -->
