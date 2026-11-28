//! @ag:role Optional Model Context Protocol adapter crate exposing the 9 token-optimized MCP tools (Phase 4).
//! @ag:gotcha Strictly capped at <= 9 focused tools to keep per-turn tool schema overhead under ~1,000 tokens.

/// Canonical bounded list of MCP tool names defined in `docs/DATA_AND_PROTOCOL.md`.
pub const MCP_TOOL_NAMES: [&str; 9] = [
    "repo_map",
    "session_start",
    "workspace_claim",
    "checkpoint_create",
    "verify_run",
    "bus_publish",
    "bus_poll",
    "workspace_sync",
    "session_promote",
];

/// Metadata describing the compiled-in MCP subsystem for Phase 0 diagnostics.
#[must_use]
pub const fn mcp_subsystem_label() -> &'static str {
    "ag-mcp (compiled; stdio server activates in Phase 4)"
}

/// Reports compile-time core features visible to the MCP adapter.
#[must_use]
pub const fn mcp_compile_features() -> ag_types::CompileFeatures {
    ag_core::core_compile_features(false, true)
}

/// Verifies the minimal `tokio` single-threaded runtime builder is linked properly for MCP stdio.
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
    }
}
