//! @ag:role Synchronous NDJSON JSON-RPC 2.0 client (`DaemonBackend`) implementing `CoordBackend` with zero `tokio`.
//! @ag:gotcha Never initialize a `tokio` runtime in this module; all IPC I/O uses blocking stdlib handles.

use ag_core::CoordBackend;
use ag_types::{
    AgError, AgResult, AnalyzeReport, BusEvent, BusPollReport, BusPollRequest, BusPublishRequest,
    Checkpoint, CheckpointCreateRequest, CheckpointRollbackReport, CheckpointRollbackRequest,
    ConflictTicket, DaemonStatusReport, DiffReport, DiffRequest, DisabledReason, Lease,
    LeaseClaimReport, LeaseClaimRequest, LeaseReleaseReport, MapOptions, MapReport,
    OutputSliceReport, PromoteReport, PromoteRequest, RpcNotification, RpcRequest, RpcResponse,
    Session, SessionDiscardReport, SessionStartReport, SessionStartRequest, ShadowMergeReport,
    StatsReport, TicketOpenRequest, TicketReplyRequest, TicketStatus, VerifyReport,
    VerifyRunRequest, WorkspaceSyncReport, WorkspaceSyncRequest,
};
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use crate::ipc::SyncIpcStream;

/// Synchronous IPC client delegating all [`CoordBackend`] calls to a running local `ag-daemon`.
#[derive(Debug, Clone)]
pub struct DaemonBackend {
    ag_dir: PathBuf,
    connect_timeout_ms: u64,
}

impl DaemonBackend {
    /// Non-blocking / fast-timeout probe used in `mode.backend = "auto"`.
    ///
    /// Returns `Some(DaemonBackend)` if the local daemon responds to `daemon.ping`, or `None` otherwise.
    #[must_use]
    pub fn probe(ag_dir: &Path, connect_timeout_ms: u64) -> Option<Self> {
        let client = Self {
            ag_dir: ag_dir.to_path_buf(),
            connect_timeout_ms,
        };
        client.ping().ok().filter(|s| s.running).map(|_| client)
    }

    /// Connects to a live local daemon and verifies responsiveness via `daemon.ping`.
    ///
    /// # Errors
    /// Returns [`AgError::DaemonUnavailable`] (`7`) if the daemon is not running or unreachable.
    pub fn connect(ag_dir: &Path, connect_timeout_ms: u64) -> AgResult<Self> {
        let client = Self {
            ag_dir: ag_dir.to_path_buf(),
            connect_timeout_ms,
        };
        let _ = client.ping()?;
        Ok(client)
    }

    /// Queries live daemon health, PID, uptime, and connected client count.
    ///
    /// # Errors
    /// Returns [`AgError::DaemonUnavailable`] if the daemon cannot be reached.
    pub fn ping(&self) -> AgResult<DaemonStatusReport> {
        self.rpc_call("daemon.ping", &json!({}))
    }

    /// Requests graceful daemon shutdown over IPC.
    ///
    /// # Errors
    /// Returns [`AgError::DaemonUnavailable`] if the daemon cannot be reached.
    pub fn shutdown(&self) -> AgResult<()> {
        let _: Value = self.rpc_call("daemon.shutdown", &json!({}))?;
        Ok(())
    }

    /// Subscribes to live pushed `event.notify` notifications (`ag bus poll --follow`).
    ///
    /// Streams NDJSON lines synchronously until `max_events` is reached (when > 0), `on_event` returns `false`,
    /// or the daemon closes the stream.
    ///
    /// # Errors
    /// Returns [`AgError::DaemonUnavailable`] or [`AgError::Io`] on transport errors.
    pub fn follow_bus<F>(
        &self,
        since_seq: i64,
        topics: &[String],
        max_events: usize,
        mut on_event: F,
    ) -> AgResult<()>
    where
        F: FnMut(BusEvent) -> AgResult<bool>,
    {
        let mut stream = SyncIpcStream::connect(&self.ag_dir, self.connect_timeout_ms)?;
        stream.set_streaming_mode();

        let req = RpcRequest::new(
            1,
            "bus.subscribe",
            json!({
                "since_seq": since_seq,
                "topics": topics,
            }),
        );
        let mut line = serde_json::to_string(&req).map_err(|err| AgError::Serialization {
            message: err.to_string(),
        })?;
        line.push('\n');
        stream
            .write_all(line.as_bytes())
            .map_err(|err| AgError::DaemonUnavailable {
                message: format!("failed writing bus.subscribe request: {err}"),
            })?;
        stream.flush().map_err(|err| AgError::DaemonUnavailable {
            message: format!("failed flushing bus.subscribe request: {err}"),
        })?;

        let mut reader = BufReader::new(stream);
        let mut first_line = String::new();
        let n = reader
            .read_line(&mut first_line)
            .map_err(|err| AgError::DaemonUnavailable {
                message: format!("failed reading bus.subscribe ack: {err}"),
            })?;
        if n == 0 {
            return Err(AgError::DaemonUnavailable {
                message: "daemon closed connection before subscribing".to_string(),
            });
        }
        let ack: RpcResponse =
            serde_json::from_str(&first_line).map_err(|err| AgError::Serialization {
                message: format!("invalid JSON-RPC subscribe ack: {err}"),
            })?;
        if let Some(rpc_err) = ack.error {
            return Err(rpc_error_to_ag_error(&rpc_err));
        }

        let mut received = 0usize;
        let mut buf = String::new();
        loop {
            buf.clear();
            let bytes = reader
                .read_line(&mut buf)
                .map_err(|err| AgError::io("reading daemon event stream", err))?;
            if bytes == 0 {
                break;
            }
            let trimmed = buf.trim();
            if trimmed.is_empty() {
                continue;
            }
            let notif: RpcNotification =
                serde_json::from_str(trimmed).map_err(|err| AgError::Serialization {
                    message: format!("invalid event.notify frame: {err}"),
                })?;
            if notif.method != "event.notify" {
                continue;
            }
            let ev = parse_notification_event(&notif.params);
            let keep_going = on_event(ev)?;
            received += 1;
            if !keep_going || (max_events > 0 && received >= max_events) {
                break;
            }
        }
        Ok(())
    }

    fn rpc_call<P: Serialize, R: DeserializeOwned>(&self, method: &str, params: &P) -> AgResult<R> {
        let mut stream = SyncIpcStream::connect(&self.ag_dir, self.connect_timeout_ms)?;
        let params_val = serde_json::to_value(params).map_err(|err| AgError::Serialization {
            message: err.to_string(),
        })?;
        let req = RpcRequest::new(1, method, params_val);
        let mut payload = serde_json::to_string(&req).map_err(|err| AgError::Serialization {
            message: err.to_string(),
        })?;
        payload.push('\n');

        stream
            .write_all(payload.as_bytes())
            .map_err(|err| AgError::DaemonUnavailable {
                message: format!("failed writing RPC `{method}`: {err}"),
            })?;
        stream.flush().map_err(|err| AgError::DaemonUnavailable {
            message: format!("failed flushing RPC `{method}`: {err}"),
        })?;

        let mut reader = BufReader::new(stream);
        let mut resp_line = String::new();
        let bytes = reader
            .read_line(&mut resp_line)
            .map_err(|err| AgError::DaemonUnavailable {
                message: format!("failed reading RPC response for `{method}`: {err}"),
            })?;
        if bytes == 0 {
            return Err(AgError::DaemonUnavailable {
                message: format!("daemon closed connection on `{method}`"),
            });
        }

        let resp: RpcResponse =
            serde_json::from_str(&resp_line).map_err(|err| AgError::Serialization {
                message: format!("invalid JSON-RPC response for `{method}`: {err}"),
            })?;

        if let Some(rpc_err) = resp.error {
            return Err(rpc_error_to_ag_error(&rpc_err));
        }

        let result_val = resp.result.unwrap_or(Value::Null);
        serde_json::from_value(result_val).map_err(|err| AgError::Serialization {
            message: format!("failed decoding RPC result for `{method}`: {err}"),
        })
    }
}

fn parse_notification_event(params: &Value) -> BusEvent {
    let seq = params.get("seq").and_then(Value::as_i64).unwrap_or(0);
    let topic = params
        .get("topic")
        .and_then(Value::as_str)
        .unwrap_or("Event")
        .to_string();
    let sender_session = params
        .get("sender_session")
        .and_then(Value::as_str)
        .unwrap_or("daemon")
        .to_string();
    let checkpoint_ref = params
        .get("checkpoint_ref")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let payload_json = match params.get("payload") {
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
        None => params
            .get("payload_json")
            .and_then(Value::as_str)
            .unwrap_or("{}")
            .to_string(),
    };
    let created_at = params
        .get("created_at")
        .and_then(Value::as_i64)
        .unwrap_or_else(ag_core::store::current_epoch_ms);

    BusEvent {
        seq,
        topic,
        sender_session,
        checkpoint_ref,
        payload_json,
        created_at,
    }
}

fn rpc_error_to_ag_error(err: &ag_types::RpcError) -> AgError {
    let exit_code = err
        .data
        .as_ref()
        .and_then(|d| d.get("exit_code"))
        .and_then(Value::as_u64)
        .unwrap_or(1);
    let hint = err
        .data
        .as_ref()
        .and_then(|d| d.get("hint"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    match exit_code {
        2 => AgError::Usage {
            message: err.message.clone(),
        },
        3 => AgError::RepoNotInitialized {
            repo_root: err.message.clone(),
        },
        4 => AgError::ConflictDetected {
            message: err.message.clone(),
        },
        5 => AgError::VerifyFailed {
            message: err.message.clone(),
        },
        6 => {
            let feature = err
                .data
                .as_ref()
                .and_then(|d| d.get("feature"))
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_string();
            let reason = match err
                .data
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(Value::as_str)
            {
                Some("compile_time") => DisabledReason::CompileTime,
                _ => DisabledReason::RuntimeConfig,
            };
            AgError::FeatureDisabled {
                feature,
                reason,
                hint,
            }
        }
        7 => AgError::DaemonUnavailable {
            message: err.message.clone(),
        },
        8 => AgError::LockTimeout {
            message: err.message.clone(),
        },
        _ => AgError::Internal {
            message: err.message.clone(),
        },
    }
}

impl CoordBackend for DaemonBackend {
    fn session_start(&self, req: SessionStartRequest) -> AgResult<SessionStartReport> {
        self.rpc_call("session.start", &req)
    }

    fn session_list(&self, include_all: bool) -> AgResult<Vec<Session>> {
        self.rpc_call("session.list", &json!({ "include_all": include_all }))
    }

    fn session_discard(&self, session_id: &str) -> AgResult<SessionDiscardReport> {
        self.rpc_call("session.discard", &json!({ "session_id": session_id }))
    }

    fn checkpoint_create(&self, req: CheckpointCreateRequest) -> AgResult<Checkpoint> {
        self.rpc_call("checkpoint.create", &req)
    }

    fn checkpoint_list(&self, session_id: &str) -> AgResult<Vec<Checkpoint>> {
        self.rpc_call("checkpoint.list", &json!({ "session_id": session_id }))
    }

    fn checkpoint_rollback(
        &self,
        req: CheckpointRollbackRequest,
    ) -> AgResult<CheckpointRollbackReport> {
        self.rpc_call("checkpoint.rollback", &req)
    }

    fn verify_run(&self, req: VerifyRunRequest) -> AgResult<VerifyReport> {
        self.rpc_call("verify.run", &req)
    }

    fn promote(&self, req: PromoteRequest) -> AgResult<PromoteReport> {
        self.rpc_call("session.promote", &req)
    }

    fn output_read(
        &self,
        ref_id: &str,
        offset: usize,
        limit: Option<usize>,
    ) -> AgResult<OutputSliceReport> {
        self.rpc_call(
            "output.read",
            &json!({ "ref_id": ref_id, "offset": offset, "limit": limit }),
        )
    }

    fn repo_map(&self, opts: MapOptions) -> AgResult<MapReport> {
        self.rpc_call("repo.map", &opts)
    }

    fn diff_session(&self, req: DiffRequest) -> AgResult<DiffReport> {
        self.rpc_call("diff.summary", &req)
    }

    fn lease_claim(&self, req: LeaseClaimRequest) -> AgResult<LeaseClaimReport> {
        self.rpc_call("lease.claim", &req)
    }

    fn lease_release(&self, session_id: &str, files: &[String]) -> AgResult<LeaseReleaseReport> {
        self.rpc_call(
            "lease.release",
            &json!({ "session_id": session_id, "files": files }),
        )
    }

    fn lease_list(&self, file_filter: Option<&str>) -> AgResult<Vec<Lease>> {
        self.rpc_call("lease.list", &json!({ "file": file_filter }))
    }

    fn bus_publish(&self, req: BusPublishRequest) -> AgResult<BusEvent> {
        self.rpc_call("bus.publish", &req)
    }

    fn bus_poll(&self, req: BusPollRequest) -> AgResult<BusPollReport> {
        self.rpc_call("bus.poll", &req)
    }

    fn ticket_open(&self, req: TicketOpenRequest) -> AgResult<ConflictTicket> {
        self.rpc_call("ticket.open", &req)
    }

    fn ticket_reply(&self, req: TicketReplyRequest) -> AgResult<ConflictTicket> {
        self.rpc_call("ticket.reply", &req)
    }

    fn ticket_resolve(&self, ticket_id: &str, note: Option<&str>) -> AgResult<ConflictTicket> {
        self.rpc_call(
            "ticket.resolve",
            &json!({ "ticket_id": ticket_id, "note": note }),
        )
    }

    fn ticket_list(&self, status: Option<TicketStatus>) -> AgResult<Vec<ConflictTicket>> {
        self.rpc_call("ticket.list", &json!({ "status": status }))
    }

    fn stats(&self, since_s: u64) -> AgResult<StatsReport> {
        self.rpc_call("stats", &json!({ "since_s": since_s }))
    }

    fn analyze(&self, session_id: Option<&str>) -> AgResult<AnalyzeReport> {
        self.rpc_call("analyze", &json!({ "session_id": session_id }))
    }

    fn check_conflicts(&self, session_id: Option<&str>) -> AgResult<ShadowMergeReport> {
        self.rpc_call("shadow.check", &json!({ "session_id": session_id }))
    }

    fn workspace_sync(&self, req: WorkspaceSyncRequest) -> AgResult<WorkspaceSyncReport> {
        self.rpc_call("workspace.sync", &req)
    }
}
