//! @ag:role MCP JSON-RPC 2.0 stdio server routing the 9 token-bounded tools to `CoordBackend`.
//! @ag:gotcha Never write logs to stdout; stdout carries exclusively newline-delimited JSON-RPC 2.0 MCP responses.

use ag_core::output_budget::enforce_output_budget;
use ag_core::store::Store;
use ag_core::CoordBackend;
use ag_types::{
    truncate_utf8_to_bytes, AgError, AgResult, BusPollRequest, BusPublishRequest,
    CheckpointCreateRequest, Config, DiffRequest, LeaseClaimRequest, MapOptions, OutputBudget,
    PromoteRequest, SessionStartRequest, VerifyRunRequest, WorkspaceSyncRequest,
};
use serde_json::{json, Value};
use std::io::{self, BufRead, Write};
use std::path::Path;

use crate::tools::tools_list_value;

const MCP_PROTOCOL_VERSION: &str = "2024-11-05";

/// Serves MCP JSON-RPC 2.0 over process `stdin`/`stdout` until EOF.
///
/// # Errors
/// Returns [`AgError::Io`] on unrecoverable stdio failure.
pub fn serve_stdio<B: CoordBackend>(
    backend: &B,
    config: &Config,
    db_path: Option<&Path>,
) -> AgResult<()> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let reader = stdin.lock();
    let writer = stdout.lock();
    serve_streams(reader, writer, backend, config, db_path)
}

/// Generic stream-based MCP JSON-RPC 2.0 loop (used by `serve_stdio` and in-memory unit tests).
///
/// # Errors
/// Returns [`AgError::Io`] on stream read/write error.
pub fn serve_streams<R, W, B>(
    mut reader: R,
    mut writer: W,
    backend: &B,
    config: &Config,
    db_path: Option<&Path>,
) -> AgResult<()>
where
    R: BufRead,
    W: Write,
    B: CoordBackend,
{
    let mut line = String::new();
    loop {
        line.clear();
        let bytes = reader
            .read_line(&mut line)
            .map_err(|err| AgError::io("reading MCP stdin", err))?;
        if bytes == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let msg: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(err) => {
                let resp = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": format!("Parse error: {err}") }
                });
                write_mcp_line(&mut writer, &resp)?;
                continue;
            }
        };

        let id = msg.get("id").cloned();
        let method = msg
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or_default();

        // JSON-RPC notifications have no `id` and must not emit a response.
        if id.is_none() || method == "notifications/initialized" {
            tracing::debug!(method, "received MCP notification");
            continue;
        }
        let req_id = id.unwrap_or(Value::Null);
        let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));

        let resp = match method {
            "initialize" => json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "protocolVersion": MCP_PROTOCOL_VERSION,
                    "capabilities": { "tools": {} },
                    "serverInfo": {
                        "name": "agent-git",
                        "version": env!("CARGO_PKG_VERSION")
                    }
                }
            }),
            "ping" => json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {}
            }),
            "tools/list" => json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": tools_list_value()
            }),
            "tools/call" => handle_tool_call(&req_id, &params, backend, config, db_path),
            other => json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "error": { "code": -32601, "message": format!("Method not found: {other}") }
            }),
        };

        write_mcp_line(&mut writer, &resp)?;
    }

    Ok(())
}

fn handle_tool_call<B: CoordBackend>(
    req_id: &Value,
    params: &Value,
    backend: &B,
    config: &Config,
    db_path: Option<&Path>,
) -> Value {
    let Some(tool_name) = params.get("name").and_then(Value::as_str) else {
        return json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "error": { "code": -32602, "message": "Missing tool `name`" }
        });
    };
    let args = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));

    let custom_max_bytes = args
        .get("max_tokens")
        .and_then(Value::as_u64)
        .and_then(|t| usize::try_from(t).ok())
        .map(|t| OutputBudget::from_tokens(t).max_bytes);
    let max_bytes = custom_max_bytes.unwrap_or(config.limits.max_output_bytes);

    match dispatch_tool(tool_name, &args, backend, config) {
        Ok(payload) => {
            let text = bound_tool_json(tool_name, &payload, max_bytes, config, db_path);
            json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "content": [{ "type": "text", "text": text }],
                    "isError": false
                }
            })
        }
        Err(err) => {
            let err_json = json!({
                "error": err.to_string(),
                "code": err.exit_code().name(),
                "exit_code": err.exit_code().code(),
                "hint": err.hint(),
            })
            .to_string();
            json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "content": [{ "type": "text", "text": err_json }],
                    "isError": true
                }
            })
        }
    }
}

#[allow(clippy::too_many_lines)]
fn dispatch_tool<B: CoordBackend>(
    tool_name: &str,
    args: &Value,
    backend: &B,
    config: &Config,
) -> AgResult<Value> {
    match tool_name {
        "repo_map" => {
            let include_leases = args
                .get("include_leases")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let report = backend.repo_map(MapOptions {
                write: false,
                check: false,
                include_leases,
            })?;
            Ok(json!({
                "branch": report.map.branch,
                "head": report.map.head,
                "files": report.map.files,
                "ignored_groups": report.map.ignored_groups,
                "active_leases": report.map.active_leases,
                "manual_flows": report.map.manual_flows,
                "truncated": false,
            }))
        }
        "session_start" => {
            let agent_id = req_str(args, "agent_id")?.to_string();
            let intent = req_str(args, "intent")?.to_string();
            let model_name = args
                .get("model_name")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            let include_map = args
                .get("include_map")
                .and_then(Value::as_bool)
                .unwrap_or(false);

            let report = backend.session_start(SessionStartRequest {
                agent_id,
                intent,
                model_name,
                base_ref: None,
            })?;

            let map = if include_map {
                backend
                    .repo_map(MapOptions {
                        write: false,
                        check: false,
                        include_leases: true,
                    })
                    .ok()
                    .map(|m| m.map)
            } else {
                None
            };

            Ok(json!({
                "session_id": report.session.id,
                "worktree_path": report.session.worktree_path,
                "base_commit": report.session.base_commit,
                "port_base": report.session.port_base,
                "map": map,
            }))
        }
        "workspace_claim" => {
            let session_id = req_str(args, "session_id")?.to_string();
            let intent = req_str(args, "intent")?.to_string();
            let files = req_str_vec(args, "files")?;
            let symbols = opt_str_vec(args, "symbols");
            let report = backend.lease_claim(LeaseClaimRequest {
                session_id,
                files,
                symbols,
                intent,
                ttl_s: 300,
                strict: false,
            })?;
            Ok(json!({
                "granted": report.granted,
                "overlaps": report.overlaps,
            }))
        }
        "checkpoint_create" => {
            let session_id = req_str(args, "session_id")?.to_string();
            let intent_note = req_str(args, "intent_note")?.to_string();

            let changed_symbols: Vec<String> = backend
                .diff_session(DiffRequest {
                    session_id: session_id.clone(),
                    summary_only: true,
                })
                .map(|d| {
                    d.files
                        .into_iter()
                        .flat_map(|f| f.changed_symbols)
                        .collect()
                })
                .unwrap_or_default();

            let ckpt = backend.checkpoint_create(CheckpointCreateRequest {
                session_id: session_id.clone(),
                intent_note,
            })?;

            let shadow_conflicts = if config.features.shadow_merge {
                backend
                    .check_conflicts(Some(&session_id))
                    .map(|s| s.conflicts)
                    .unwrap_or_default()
            } else {
                Vec::new()
            };

            Ok(json!({
                "checkpoint_id": ckpt.id,
                "seq": ckpt.seq,
                "git_commit": ckpt.git_commit,
                "checkpoint_ref": format!("refs/ag/checkpoints/{session_id}/{:04}", ckpt.seq),
                "files_changed": ckpt.files_changed,
                "changed_symbols": changed_symbols,
                "shadow_conflicts": shadow_conflicts,
            }))
        }
        "verify_run" => {
            let session_id = req_str(args, "session_id")?.to_string();
            let checkpoint_id = args
                .get("checkpoint_id")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            let full_log = args
                .get("full_log")
                .and_then(Value::as_bool)
                .unwrap_or(false);

            let report = backend.verify_run(VerifyRunRequest {
                session_id,
                checkpoint_id,
                full_log,
            })?;

            Ok(json!({
                "passed": report.passed,
                "duration_ms": report.duration_ms,
                "failed_command": report.failed_command,
                "stderr_tail": report.stderr_tail,
                "truncated": report.truncated,
                "full_ref": report.full_ref,
            }))
        }
        "bus_publish" => {
            let session_id = req_str(args, "session_id")?.to_string();
            let topic = req_str(args, "topic")?.to_string();
            let payload_val = args.get("payload").cloned().unwrap_or_else(|| json!({}));
            let payload_json = match payload_val {
                Value::String(s) => s,
                other => other.to_string(),
            };
            let checkpoint_ref = args
                .get("checkpoint_ref")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);

            let ev = backend.bus_publish(BusPublishRequest {
                session_id,
                topic,
                payload_json,
                checkpoint_ref,
            })?;
            Ok(json!({ "seq": ev.seq }))
        }
        "bus_poll" => {
            let since_seq = args.get("since_seq").and_then(Value::as_i64).unwrap_or(0);
            let topics = opt_str_vec(args, "topics");
            let limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .and_then(|v| usize::try_from(v).ok())
                .unwrap_or(50);

            let report = backend.bus_poll(BusPollRequest {
                since_seq,
                topics,
                limit,
            })?;
            Ok(json!({
                "events": report.events,
                "latest_seq": report.latest_seq,
                "truncated": report.truncated,
            }))
        }
        "workspace_sync" => {
            let session_id = req_str(args, "session_id")?.to_string();
            let peer_checkpoint_ref = req_str(args, "peer_checkpoint_ref")?.to_string();
            let report = backend.workspace_sync(WorkspaceSyncRequest {
                session_id,
                peer_checkpoint_ref,
            })?;
            Ok(json!({
                "merged_cleanly": report.merged_cleanly,
                "conflicts": report.conflicts,
            }))
        }
        "session_promote" => {
            let session_id = req_str(args, "session_id")?.to_string();
            let target_branch = req_str(args, "target_branch")?.to_string();
            let commit_message = req_str(args, "commit_message")?.to_string();
            let report = backend.promote(PromoteRequest {
                session_id,
                target_branch: Some(target_branch),
                commit_message,
                skip_verify: false,
            })?;
            Ok(json!({
                "promoted_commit": report.promoted_commit,
                "verify_status": report.verify_status,
                "map_updated": report.map_updated,
            }))
        }
        other => Err(AgError::Usage {
            message: format!("unknown MCP tool `{other}`"),
        }),
    }
}

fn bound_tool_json(
    tool_name: &str,
    payload: &Value,
    max_bytes: usize,
    config: &Config,
    db_path: Option<&Path>,
) -> String {
    let serialized = serde_json::to_string(payload).unwrap_or_else(|_| "{}".to_string());
    if max_bytes == 0 || serialized.len() <= max_bytes {
        return serialized;
    }

    let store = db_path
        .filter(|p| p.is_file())
        .and_then(|p| Store::open(p, config.limits.sqlite_cache_kb).ok());
    let budget = OutputBudget::from_bytes(max_bytes, true);
    let full_ref = enforce_output_budget(
        &serialized,
        budget,
        &format!("mcp.{tool_name}"),
        None,
        store.as_ref(),
        config.limits.max_event_retention_days,
    )
    .ok()
    .and_then(|t| t.full_ref);

    let preview_cap = max_bytes.saturating_sub(140).max(32);
    let preview = truncate_utf8_to_bytes(&serialized, preview_cap).content;
    json!({
        "truncated": true,
        "full_ref": full_ref,
        "raw_bytes": serialized.len(),
        "preview": preview,
    })
    .to_string()
}

fn req_str<'a>(args: &'a Value, key: &str) -> AgResult<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| AgError::Usage {
            message: format!("missing required argument `{key}`"),
        })
}

fn req_str_vec(args: &Value, key: &str) -> AgResult<Vec<String>> {
    let arr = args
        .get(key)
        .and_then(Value::as_array)
        .ok_or_else(|| AgError::Usage {
            message: format!("missing required string array `{key}`"),
        })?;
    Ok(arr
        .iter()
        .filter_map(Value::as_str)
        .map(ToOwned::to_owned)
        .collect())
}

fn opt_str_vec(args: &Value, key: &str) -> Vec<String> {
    args.get(key)
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn write_mcp_line<W: Write>(writer: &mut W, value: &Value) -> AgResult<()> {
    let line = serde_json::to_string(value).map_err(|err| AgError::Serialization {
        message: err.to_string(),
    })?;
    writeln!(writer, "{line}").map_err(|err| AgError::io("writing MCP stdout", err))?;
    writer
        .flush()
        .map_err(|err| AgError::io("flushing MCP stdout", err))
}
