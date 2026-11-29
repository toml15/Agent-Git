# Area Structure: `crates-ag-mcp`

<!-- ag:auto:start section="area" -->
- `crates/ag-mcp/Cargo.toml`
- `crates/ag-mcp/src/lib.rs` — Optional Model Context Protocol adapter crate exposing the 9 token-optimized MCP tools over stdio. *(gotcha: Strictly capped at <= 9 focused tools to keep per-turn tool schema overhead under ~1,000 tokens; zero `tokio` dependency.)*
- `crates/ag-mcp/src/server.rs` — MCP JSON-RPC 2.0 stdio server routing the 9 token-bounded tools to `CoordBackend`. *(gotcha: Never write logs to stdout; stdout carries exclusively newline-delimited JSON-RPC 2.0 MCP responses.)*
- `crates/ag-mcp/src/tools.rs` — Lean Model Context Protocol (MCP) 9-tool definitions and JSON-RPC schema (< 1,000 tokens total). *(gotcha: Keep tool count <= 9 and descriptions ultra-concise so `tools/list` stays under ~1,000 tokens.)*
<!-- ag:auto:end -->
