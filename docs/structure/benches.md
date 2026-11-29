# Area Structure: `benches`

<!-- ag:auto:start section="area" -->
- `benches/ag_benchmarks.rs` — Criterion micro- and macro-benchmarks for cold-start discovery, checkpoints, repo maps, SQLite leases, and shadow-merge checks. *(gotcha: Benchmarks mutate temporary git repos on disk; keep setup outside `b.iter` so only the hot path is measured.)*
- `benches/token_savings.rs` — Reproducible Token-Savings Benchmark comparing Standard Git raw outputs vs `ag` compact/MCP outputs. *(gotcha: Asserts the >= 60% token reduction target and < 1,000-token MCP schema budget from `docs/EFFICIENCY.md`.)*
<!-- ag:auto:end -->
