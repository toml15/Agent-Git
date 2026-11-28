//! @ag:role Optional background coordination daemon crate (single-threaded tokio UDS server, implemented in Phase 3).
//! @ag:gotcha Keep runtime single-threaded (`Builder::new_current_thread`) and never pull `tokio` `full` features.

/// Metadata describing the compiled-in daemon subsystem for Phase 0 diagnostics.
#[must_use]
pub const fn daemon_subsystem_label() -> &'static str {
    "ag-daemon (compiled; server activates in Phase 3)"
}

/// Reports compile-time core features visible to the daemon subsystem.
#[must_use]
pub const fn daemon_compile_features() -> ag_types::CompileFeatures {
    ag_core::core_compile_features(true, false)
}

/// Verifies the minimal `tokio` single-threaded runtime builder is linked properly without spawning threads.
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
    fn single_threaded_runtime_builds() {
        assert!(verify_runtime_support().is_ok());
        assert!(daemon_subsystem_label().contains("ag-daemon"));
    }
}
