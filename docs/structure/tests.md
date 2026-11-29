# Area Structure: `tests`

<!-- ag:auto:start section="area" -->
- `tests/multi_agent_e2e.rs` — End-to-end multi-agent simulation exercising daemon IPC, MCP stdio server, `repo_map` leases, handoff sync, shadow-merge conflict alerts, rollback, verify, and conflict-free promote. *(gotcha: Always guard spawned daemons with an RAII Drop helper so failed assertions never leave orphan background processes.)*
<!-- ag:auto:end -->
