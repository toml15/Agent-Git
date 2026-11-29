//! @ag:role Lean Model Context Protocol (MCP) 9-tool definitions and JSON-RPC schema (< 1,000 tokens total).
//! @ag:gotcha Keep tool count <= 9 and descriptions ultra-concise so `tools/list` stays under ~1,000 tokens.

use serde_json::{json, Value};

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

/// Returns the compact MCP `tools/list` payload covering all 9 token-optimized tools.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn tools_list_value() -> Value {
    json!({
        "tools": [
            {
                "name": "repo_map",
                "description": "Deterministic repo map with @ag:role headers, ignored groups, and active leases.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "include_leases": { "type": "boolean" },
                        "max_tokens": { "type": "integer" }
                    }
                }
            },
            {
                "name": "session_start",
                "description": "Start isolated Git worktree session with deterministic AG_PORT_BASE.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "agent_id": { "type": "string" },
                        "intent": { "type": "string" },
                        "model_name": { "type": "string" },
                        "include_map": { "type": "boolean" }
                    },
                    "required": ["agent_id", "intent"]
                }
            },
            {
                "name": "workspace_claim",
                "description": "Atomically claim file or AST-symbol intent leases with overlap warnings.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "session_id": { "type": "string" },
                        "files": { "type": "array", "items": { "type": "string" } },
                        "symbols": { "type": "array", "items": { "type": "string" } },
                        "intent": { "type": "string" }
                    },
                    "required": ["session_id", "files", "intent"]
                }
            },
            {
                "name": "checkpoint_create",
                "description": "Create fast gix snapshot commit with changed symbols and shadow conflicts.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "session_id": { "type": "string" },
                        "intent_note": { "type": "string" }
                    },
                    "required": ["session_id", "intent_note"]
                }
            },
            {
                "name": "verify_run",
                "description": "Run verification commands in session worktree; returns bounded tail and full_ref.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "session_id": { "type": "string" },
                        "checkpoint_id": { "type": "string" },
                        "full_log": { "type": "boolean" }
                    },
                    "required": ["session_id"]
                }
            },
            {
                "name": "bus_publish",
                "description": "Publish structured coordination event to multi-agent event bus.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "session_id": { "type": "string" },
                        "topic": { "type": "string" },
                        "payload": {},
                        "checkpoint_ref": { "type": "string" }
                    },
                    "required": ["session_id", "topic", "payload"]
                }
            },
            {
                "name": "bus_poll",
                "description": "Poll cursor-paginated events after since_seq.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "since_seq": { "type": "integer" },
                        "topics": { "type": "array", "items": { "type": "string" } },
                        "limit": { "type": "integer" }
                    },
                    "required": ["since_seq"]
                }
            },
            {
                "name": "workspace_sync",
                "description": "3-way merge a peer checkpoint ref into an active session worktree.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "session_id": { "type": "string" },
                        "peer_checkpoint_ref": { "type": "string" }
                    },
                    "required": ["session_id", "peer_checkpoint_ref"]
                }
            },
            {
                "name": "session_promote",
                "description": "Enforce verify gate, squash clean commit onto branch, and update STRUCTURE.md.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "session_id": { "type": "string" },
                        "target_branch": { "type": "string" },
                        "commit_message": { "type": "string" }
                    },
                    "required": ["session_id", "target_branch", "commit_message"]
                }
            }
        ]
    })
}

/// Returns `(serialized_bytes, estimated_tokens)` for the `tools/list` MCP schema.
#[must_use]
pub fn schema_token_metrics() -> (usize, usize) {
    let serialized = serde_json::to_string(&tools_list_value()).unwrap_or_default();
    let bytes = serialized.len();
    (bytes, bytes / 4)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn mcp_schema_is_strictly_bounded_under_1000_tokens() {
        let val = tools_list_value();
        let tools = val["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 9);
        for (i, expected) in MCP_TOOL_NAMES.iter().enumerate() {
            assert_eq!(tools[i]["name"].as_str(), Some(*expected));
        }

        let (bytes, est_tokens) = schema_token_metrics();
        assert!(
            est_tokens < 1000,
            "MCP tools/list schema exceeded 1000 token budget: {bytes} bytes (~{est_tokens} tokens)"
        );
    }
}
