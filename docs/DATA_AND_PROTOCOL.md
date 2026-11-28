# Data Model, Git Refs, Repo Map & IPC/MCP Protocol (`agent-git`)

## 1. Git Reference Namespace
All internal Git state lives under `refs/ag/` so standard `git branch` and `git log` remain completely uncluttered:
- `refs/ag/sessions/<session-id>` — Current HEAD of an active agent worktree.
- `refs/ag/checkpoints/<session-id>/<seq>` — Immutable commit snapshot for speculative attempt `<seq>` (zero-padded, e.g., `0001`).
- `refs/ag/archive/<session-id>` — Optional retained pointer for discarded sessions (pruned after retention limit).

---

## 2. Deterministic Repo Map Format (`STRUCTURE.md` & Annotations)

### Source-File Header Annotations (Language-Agnostic)
Scanned deterministically from the first 30 lines of any tracked source file (supporting `//!`, `//`, `#`, `--`, `/*` comment prefixes):
- `@ag:role <one-line description>` — Primary responsibility of the file.
- `@ag:gotcha <one-line warning>` — Critical invariant, lock ordering, or pitfall for agents.

### Managed Markers in `STRUCTURE.md`
`ag map --write` updates ONLY deterministic sections wrapped in auto markers and NEVER modifies manual domain-flow sections:
```markdown
<!-- ag:auto:start section="header" -->
Stand: 2026-11-28 | Commit: a1b2c3d | Branch: main
<!-- ag:auto:end -->

<!-- ag:auto:start section="tree" -->
... generated directory tree + modular file index + @ag:role/@ag:gotcha + ignored file group counts ...
<!-- ag:auto:end -->

<!-- ag:manual:start section="flows" -->
... human or agent curated domain end-to-end flows (preserved verbatim across regenerations) ...
<!-- ag:manual:end -->
```
- `ag map --check` computes the expected auto blocks in memory and exits `5` (`VERIFY_FAILED`) if drift is detected (or missing `@ag:role` when `require_annotations = true`).

---

## 3. SQLite Schema (`.ag/state.db`, WAL Mode)

All timestamps are Unix epoch milliseconds (`INTEGER`). IDs use sortable ULIDs (`TEXT`).

```sql
CREATE TABLE IF NOT EXISTS schema_migrations (
    version     INTEGER PRIMARY KEY,
    applied_at  INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS sessions (
    id              TEXT PRIMARY KEY,          -- ULID, e.g. "ses_01J..."
    agent_id        TEXT NOT NULL,
    intent          TEXT NOT NULL,
    base_commit     TEXT NOT NULL,             -- 40-char SHA
    worktree_path   TEXT NOT NULL,
    port_base       INTEGER NOT NULL,
    status          TEXT NOT NULL,             -- "active" | "promoted" | "discarded"
    model_name      TEXT,
    created_at      INTEGER NOT NULL,
    updated_at      INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS checkpoints (
    id              TEXT PRIMARY KEY,
    session_id      TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    seq             INTEGER NOT NULL,
    git_commit      TEXT NOT NULL,
    intent_note     TEXT NOT NULL,
    files_changed   INTEGER NOT NULL,
    diff_bytes      INTEGER NOT NULL,
    verify_status   TEXT NOT NULL DEFAULT 'pending', -- "pending" | "passed" | "failed" | "skipped"
    verify_log_ref  TEXT,                      -- FK pointer to output_blobs.id
    created_at      INTEGER NOT NULL,
    UNIQUE(session_id, seq)
);

CREATE TABLE IF NOT EXISTS leases (
    id              TEXT PRIMARY KEY,
    session_id      TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    file_path       TEXT NOT NULL,             -- Repo-relative POSIX path
    symbol_name     TEXT,                      -- NULL = whole file; non-NULL = AST symbol
    intent          TEXT NOT NULL,
    acquired_at     INTEGER NOT NULL,
    expires_at      INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_leases_path ON leases(file_path, expires_at);

CREATE TABLE IF NOT EXISTS events (
    seq             INTEGER PRIMARY KEY AUTOINCREMENT,
    topic           TEXT NOT NULL,             -- e.g. "ContractReady", "ConflictAlert", "CheckpointCreated"
    sender_session  TEXT NOT NULL,
    checkpoint_ref  TEXT,                      -- Optional Git SHA / ref
    payload_json    TEXT NOT NULL,
    created_at      INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_events_topic ON events(topic, seq);

CREATE TABLE IF NOT EXISTS conflict_tickets (
    id              TEXT PRIMARY KEY,
    file_path       TEXT NOT NULL,
    session_a       TEXT NOT NULL,
    session_b       TEXT NOT NULL,
    status          TEXT NOT NULL,             -- "open" | "resolved" | "escalated"
    rounds_used     INTEGER NOT NULL DEFAULT 0,
    max_rounds      INTEGER NOT NULL DEFAULT 2,
    messages_json   TEXT NOT NULL DEFAULT '[]',
    created_at      INTEGER NOT NULL,
    updated_at      INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS output_blobs (
    id              TEXT PRIMARY KEY,          -- ULID, e.g. "out_01J..."
    command         TEXT NOT NULL,
    session_id      TEXT,
    content         TEXT NOT NULL,
    byte_len        INTEGER NOT NULL,
    created_at      INTEGER NOT NULL,
    expires_at      INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_output_blobs_exp ON output_blobs(expires_at);

CREATE TABLE IF NOT EXISTS metrics (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    command         TEXT NOT NULL,
    backend         TEXT NOT NULL,             -- "direct" | "daemon"
    session_id      TEXT,
    duration_us     INTEGER NOT NULL,
    exit_code       INTEGER NOT NULL,
    output_bytes    INTEGER NOT NULL DEFAULT 0,
    raw_est_bytes   INTEGER NOT NULL DEFAULT 0, -- Estimated raw git/log bytes for token-savings stats
    extra_json      TEXT,
    created_at      INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_metrics_cmd ON metrics(command, created_at);
```

---

## 4. Daemon IPC Protocol (NDJSON JSON-RPC 2.0 over Unix Domain Socket)
- **Socket Path:** `<repo-root>/.ag/daemon.sock`
- **Framing:** Newline-delimited JSON (`\n`-terminated UTF-8 lines). Easy to inspect with `socat` and zero framing overhead.
- **Request:**
  ```json
  {"jsonrpc":"2.0","id":1,"method":"lease.claim","params":{"session_id":"ses_01J...","files":["src/auth.rs"],"intent":"Add OAuth token refresh","ttl_s":300}}
  ```
- **Response (Success):**
  ```json
  {"jsonrpc":"2.0","id":1,"result":{"granted":true,"overlaps":[{"session_id":"ses_01H...","file":"src/auth.rs","symbol":"AuthToken","intent":"Refactor JWT expiry"}]}}
  ```
- **Server Push Notification (Subscribed Clients):**
  ```json
  {"jsonrpc":"2.0","method":"event.notify","params":{"seq":42,"topic":"ConflictAlert","sender_session":"daemon","payload":{"file":"src/auth.rs","ticket_id":"tkt_01J..."}}}
  ```

---

## 5. Minimal Token-Optimized MCP Tool Surface (`ag-mcp`)
Strictly capped at **9 focused tools** to keep per-turn schema overhead under ~1,000 tokens. Every tool enforces `max_output_bytes` and returns compact structured JSON:

1. `repo_map(include_leases?, max_tokens?)` -> `{ branch, head, files[{path, role, gotcha?, symbols?}], ignored_groups[], active_leases[], manual_flows?, truncated, full_ref? }`
2. `session_start(agent_id, intent, model_name?, include_map?)` -> `{ session_id, worktree_path, base_commit, port_base, map? }`
3. `workspace_claim(session_id, files, symbols?, intent)` -> `{ granted, overlaps[] }`
4. `checkpoint_create(session_id, intent_note)` -> `{ checkpoint_id, seq, git_commit, files_changed, changed_symbols[], shadow_conflicts[] }`
5. `verify_run(session_id, checkpoint_id?, full_log?)` -> `{ passed, duration_ms, failed_command?, stderr_tail?, truncated, full_ref? }`
6. `bus_publish(session_id, topic, payload, checkpoint_ref?)` -> `{ seq }`
7. `bus_poll(since_seq, topics?, limit?)` -> `{ events[], latest_seq, truncated }`
8. `workspace_sync(session_id, peer_checkpoint_ref)` -> `{ merged_cleanly, conflicts[] }`
9. `session_promote(session_id, target_branch, commit_message)` -> `{ promoted_commit, verify_status, map_updated }`
