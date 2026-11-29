//! @ag:role Optional background coordination daemon (`tokio` `current_thread` server) and synchronous IPC client (`DaemonBackend`).
//! @ag:gotcha Server uses single-threaded `tokio` + bounded channels; `DaemonBackend` client is 100% synchronous with zero `tokio` runtime.

pub mod client;
pub mod ipc;
pub mod server;

pub use client::DaemonBackend;
pub use ipc::{
    cleanup_stale_files, endpoint_for_repo, is_lock_held, lock_file_path, pid_file_path,
    read_pid_info, sock_file_path, DaemonPidInfo,
};
pub use server::run_daemon_server;

/// Metadata describing the compiled-in daemon subsystem for diagnostics.
#[must_use]
pub const fn daemon_subsystem_label() -> &'static str {
    "ag-daemon (single-threaded tokio IPC server + sync client)"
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
