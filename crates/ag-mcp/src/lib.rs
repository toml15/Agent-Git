//! @ag:role Optional Model Context Protocol adapter crate exposing the 9 token-optimized MCP tools over stdio.
//! @ag:gotcha Strictly capped at <= 9 focused tools to keep per-turn tool schema overhead under ~1,000 tokens.

pub mod server;
pub mod tools;

pub use server::{serve_stdio, serve_streams};
pub use tools::{schema_token_metrics, tools_list_value, MCP_TOOL_NAMES};

/// Metadata describing the compiled-in MCP subsystem for diagnostics.
#[must_use]
pub const fn mcp_subsystem_label() -> &'static str {
    "ag-mcp (9 token-optimized MCP tools over stdio)"
}

/// Reports compile-time core features visible to the MCP adapter.
#[must_use]
pub const fn mcp_compile_features() -> ag_types::CompileFeatures {
    ag_core::core_compile_features(false, true)
}

/// Verifies the minimal `tokio` single-threaded runtime builder is linked properly for MCP adapters.
///
/// # Errors
/// Returns [`ag_types::AgError::Internal`] if creating a `current_thread` tokio runtime fails.
pub fn verify_runtime_support() -> ag_types::AgResult<()> {
    let _rt = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .map_err(|err| ag_types::AgError::Internal {
            message: format!("failed to build single-threaded tokio runtime: {err}"),
        })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_tool_surface_is_strictly_bounded() {
        assert_eq!(MCP_TOOL_NAMES.len(), 9);
        assert!(mcp_subsystem_label().contains("ag-mcp"));
        assert!(verify_runtime_support().is_ok());
    }
}
