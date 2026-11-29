# Area Structure: `crates-ag-daemon`

<!-- ag:auto:start section="area" -->
- `crates/ag-daemon/Cargo.toml`
- `crates/ag-daemon/src/lib.rs` — Optional background coordination daemon crate (single-threaded tokio UDS server, implemented in Phase 3). *(gotcha: Keep runtime single-threaded (`Builder::new_current_thread`) and never pull `tokio` `full` features.)*
<!-- ag:auto:end -->
