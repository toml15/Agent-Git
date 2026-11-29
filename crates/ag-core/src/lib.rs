//! @ag:role Synchronous domain engine for agent-git: Git discovery, SQLite WAL store, output budgeting, and diagnostics.
//! @ag:gotcha Must remain 100% synchronous; NEVER depend on tokio or any async runtime.

#[cfg(feature = "analyze")]
pub mod analytics;
pub mod ast;
pub mod backend;
pub mod doctor;
pub mod git;
#[cfg(feature = "repo-map")]
pub mod map;
pub mod output_budget;
pub mod repo;
#[cfg(feature = "shadow-merge")]
pub mod shadow;
pub mod store;
pub mod verify;

pub use backend::{CoordBackend, DirectBackend};

use ag_types::{AgError, AgResult, CompileFeatures, DisabledReason};

/// Returns compile-time feature flags enabled in `ag-core` (with daemon/mcp provided by the caller binary).
#[must_use]
pub const fn core_compile_features(daemon: bool, mcp: bool) -> CompileFeatures {
    CompileFeatures {
        daemon,
        comms: cfg!(feature = "comms"),
        mcp,
        ast_leases: cfg!(feature = "ast-leases"),
        shadow_merge: cfg!(feature = "shadow-merge"),
        analyze: cfg!(feature = "analyze"),
        repo_map: cfg!(feature = "repo-map"),
    }
}

/// Enforces the mandatory `FeatureDisabled` contract (exit code `6`) for explicitly invoked subsystems.
///
/// # Errors
/// Returns [`AgError::FeatureDisabled`] when either the compile-time Cargo feature or runtime config toggle is disabled.
pub fn ensure_feature_enabled(
    feature_name: &str,
    compiled_in: bool,
    runtime_enabled: bool,
    config_key: &str,
    cargo_feature: &str,
) -> AgResult<()> {
    if !compiled_in {
        return Err(AgError::feature_disabled(
            feature_name,
            DisabledReason::CompileTime,
            format!("Rebuild `ag` with Cargo feature `{cargo_feature}` enabled."),
        ));
    }
    if !runtime_enabled {
        return Err(AgError::feature_disabled(
            feature_name,
            DisabledReason::RuntimeConfig,
            format!("Enable `{config_key} = true` in `.ag/config.toml` or via environment."),
        ));
    }
    Ok(())
}

/// Helper verifying optional `tree-sitter` dependency compiles cleanly when `ast-leases` is enabled.
#[cfg(feature = "ast-leases")]
#[must_use]
pub fn ast_parser_available() -> bool {
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&tree_sitter_rust::LANGUAGE.into())
        .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ag_types::ExitCode;

    #[test]
    fn feature_gate_returns_exit_code_six() {
        let err = ensure_feature_enabled("comms", true, false, "features.comms", "comms")
            .err()
            .map(|e| e.exit_code());
        assert_eq!(err, Some(ExitCode::FeatureDisabled));

        let err_compile = ensure_feature_enabled("comms", false, true, "features.comms", "comms")
            .err()
            .map(|e| e.exit_code());
        assert_eq!(err_compile, Some(ExitCode::FeatureDisabled));

        assert!(ensure_feature_enabled("comms", true, true, "features.comms", "comms").is_ok());
    }

    #[cfg(feature = "ast-leases")]
    #[test]
    fn ast_leases_feature_loads_rust_grammar() {
        assert!(ast_parser_available());
    }
}
