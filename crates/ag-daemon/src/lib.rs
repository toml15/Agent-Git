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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_threaded_runtime_builds() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build();
        assert!(rt.is_ok());
        assert!(daemon_subsystem_label().contains("ag-daemon"));
    }
}
