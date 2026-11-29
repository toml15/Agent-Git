//! @ag:role Optional Model Context Protocol adapter crate exposing the 9 token-optimized MCP tools over stdio.
//! @ag:gotcha Strictly capped at <= 9 focused tools to keep per-turn tool schema overhead under ~1,000 tokens; zero `tokio` dependency.

pub mod server;
pub mod tools;

pub use server::{serve_stdio, serve_streams};
pub use tools::{schema_token_metrics, tools_list_value, MCP_TOOL_NAMES};

/// Metadata describing the compiled-in MCP subsystem for diagnostics.
#[must_use]
pub const fn mcp_subsystem_label() -> &'static str {
    "ag-mcp (9 token-optimized MCP tools over stdio)"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_tool_surface_is_strictly_bounded() {
        assert_eq!(MCP_TOOL_NAMES.len(), 9);
        assert!(mcp_subsystem_label().contains("ag-mcp"));
    }
}
