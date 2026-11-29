# Area Structure: `crates-ag-daemon`

<!-- ag:auto:start section="area" -->
- `crates/ag-daemon/Cargo.toml`
- `crates/ag-daemon/src/client.rs` — Synchronous NDJSON JSON-RPC 2.0 client (`DaemonBackend`) implementing `CoordBackend` with zero `tokio`. *(gotcha: Never initialize a `tokio` runtime in this module; all IPC I/O uses blocking stdlib handles.)*
- `crates/ag-daemon/src/ipc.rs` — Cross-platform IPC endpoint resolution, advisory lockfile helpers, and synchronous client transport. *(gotcha: Uses `unsafe_code = "forbid"` — Unix Domain Socket on Unix, Named Pipe on Windows, advisory lock via `File::try_lock`.)*
- `crates/ag-daemon/src/lib.rs` — Optional background coordination daemon (`tokio` `current_thread` server) and synchronous IPC client (`DaemonBackend`). *(gotcha: Server uses single-threaded `tokio` + bounded channels; `DaemonBackend` client is 100% synchronous with zero `tokio` runtime.)*
- `crates/ag-daemon/src/server.rs` — Single-threaded `tokio` NDJSON JSON-RPC 2.0 daemon server with live broadcast, idle shutdown, and shadow-merge worker. *(gotcha: Always runs on `Builder::new_current_thread()` + bounded channels; never spawns shadow-merge task if disabled.)*
<!-- ag:auto:end -->
