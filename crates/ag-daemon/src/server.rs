//! @ag:role Single-threaded `tokio` NDJSON JSON-RPC 2.0 daemon server with live broadcast, idle shutdown, and shadow-merge worker.
//! @ag:gotcha Always runs on `Builder::new_current_thread()` + bounded channels; never spawns shadow-merge task if disabled.

use ag_core::repo::RepoContext;
use ag_core::store::{current_epoch_ms, Store};
use ag_core::{CoordBackend, DirectBackend};
use ag_types::WorkspaceSyncRequest;
use ag_types::{
    AgError, AgResult, BusEvent, BusPollRequest, BusPublishRequest, CheckpointCreateRequest,
    CheckpointRollbackRequest, Config, DaemonStatusReport, DiffRequest, DisabledReason,
    LeaseClaimRequest, MapOptions, PromoteRequest, RpcError, RpcNotification, RpcRequest,
    RpcResponse, SessionStartRequest, TicketOpenRequest, TicketReplyRequest, TicketStatus,
    VerifyRunRequest,
};
use serde_json::{json, Value};
use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{broadcast, mpsc, watch};

use crate::ipc::{
    acquire_daemon_lock, endpoint_for_repo, pid_file_path, sock_file_path, DaemonPidInfo,
};

struct DaemonState {
    repo_ctx: RepoContext,
    config: Config,
    backend: DirectBackend,
    endpoint: String,
    started_at: Instant,
    last_activity: Cell<Instant>,
    connected_clients: Cell<u64>,
    broadcast_tx: broadcast::Sender<RpcNotification>,
    shadow_tx: Option<mpsc::Sender<String>>,
    shutdown_tx: watch::Sender<bool>,
}

impl DaemonState {
    fn touch(&self) {
        self.last_activity.set(Instant::now());
    }

    fn inc_clients(&self) {
        self.connected_clients
            .set(self.connected_clients.get().saturating_add(1));
        self.touch();
    }

    fn dec_clients(&self) {
        self.connected_clients
            .set(self.connected_clients.get().saturating_sub(1));
        self.touch();
    }

    fn status(&self) -> DaemonStatusReport {
        DaemonStatusReport {
            running: true,
            pid: Some(std::process::id()),
            endpoint: self.endpoint.clone(),
            uptime_s: Some(self.started_at.elapsed().as_secs()),
            connected_clients: Some(self.connected_clients.get()),
            shadow_merge_enabled: self.shadow_tx.is_some(),
            idle_timeout_s: self.config.mode.daemon_idle_timeout_s,
        }
    }

    fn notify_event(&self, ev: &BusEvent) {
        let payload_val: Value = serde_json::from_str(&ev.payload_json)
            .unwrap_or_else(|_| Value::String(ev.payload_json.clone()));
        let notif = RpcNotification {
            jsonrpc: "2.0".to_string(),
            method: "event.notify".to_string(),
            params: json!({
                "seq": ev.seq,
                "topic": ev.topic,
                "sender_session": ev.sender_session,
                "checkpoint_ref": ev.checkpoint_ref,
                "payload": payload_val,
                "created_at": ev.created_at,
            }),
        };
        let _ = self.broadcast_tx.send(notif);
    }

    fn notify_synthetic(&self, topic: &str, sender: &str, payload: &Value) {
        let notif = RpcNotification {
            jsonrpc: "2.0".to_string(),
            method: "event.notify".to_string(),
            params: json!({
                "seq": 0,
                "topic": topic,
                "sender_session": sender,
                "payload": payload,
                "created_at": current_epoch_ms(),
            }),
        };
        let _ = self.broadcast_tx.send(notif);
    }
}

/// Runs the local `agent-git` coordination daemon on a single-threaded `tokio` runtime until shutdown or idle timeout.
///
/// # Errors
/// Returns [`AgError`] if lock acquisition, IPC binding, or runtime creation fails.
pub fn run_daemon_server(repo_ctx: RepoContext, config: Config) -> AgResult<()> {
    let Some(_lock_file) = acquire_daemon_lock(&repo_ctx.ag_dir)? else {
        tracing::info!("another daemon instance already holds .ag/daemon.lock; exiting");
        return Ok(());
    };

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()
        .map_err(|err| AgError::Internal {
            message: format!("failed to build current_thread tokio runtime: {err}"),
        })?;

    let ag_dir_cleanup = repo_ctx.ag_dir.clone();
    let local = tokio::task::LocalSet::new();
    let res = rt.block_on(local.run_until(run_async_server(repo_ctx, config)));

    // Always clean up PID and socket/endpoint marker files on graceful shutdown
    let _ = std::fs::remove_file(sock_file_path(&ag_dir_cleanup));
    let _ = std::fs::remove_file(pid_file_path(&ag_dir_cleanup));
    res
}

async fn run_async_server(repo_ctx: RepoContext, config: Config) -> AgResult<()> {
    let endpoint = endpoint_for_repo(&repo_ctx.ag_dir);
    let pid_info = DaemonPidInfo {
        pid: std::process::id(),
        endpoint: endpoint.clone(),
        started_at_ms: current_epoch_ms(),
    };
    let pid_json =
        serde_json::to_string_pretty(&pid_info).map_err(|err| AgError::Serialization {
            message: err.to_string(),
        })?;
    std::fs::write(pid_file_path(&repo_ctx.ag_dir), pid_json)
        .map_err(|err| AgError::io("writing .ag/daemon.pid", err))?;

    let cap = config.limits.broadcast_channel_capacity.max(16);
    let (broadcast_tx, _) = broadcast::channel::<RpcNotification>(cap);
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    // Zero-cost disabled feature rule: spawn shadow-merge background worker ONLY when enabled.
    let core_feats = ag_core::core_compile_features(true, false);
    let shadow_enabled = core_feats.shadow_merge && config.features.shadow_merge;
    let (shadow_tx, shadow_rx) = if shadow_enabled {
        let (tx, rx) = mpsc::channel::<String>(64);
        (Some(tx), Some(rx))
    } else {
        tracing::trace!(
            feature = "shadow_merge",
            "skipped disabled background worker"
        );
        (None, None)
    };

    let backend = DirectBackend::new(repo_ctx.clone(), config.clone());
    let now = Instant::now();
    let state = Rc::new(DaemonState {
        repo_ctx,
        config,
        backend,
        endpoint: endpoint.clone(),
        started_at: now,
        last_activity: Cell::new(now),
        connected_clients: Cell::new(0),
        broadcast_tx,
        shadow_tx,
        shutdown_tx: shutdown_tx.clone(),
    });

    if let Some(rx) = shadow_rx {
        let worker_state = Rc::clone(&state);
        let mut worker_shutdown = shutdown_rx.clone();
        tokio::task::spawn_local(async move {
            run_shadow_merge_worker(worker_state, rx, &mut worker_shutdown).await;
        });
    }

    // Idle housekeeping (WAL checkpoint + output_blobs pruning) and optional idle auto-shutdown
    {
        let hk_state = Rc::clone(&state);
        let mut hk_shutdown = shutdown_rx.clone();
        tokio::task::spawn_local(async move {
            run_housekeeping_loop(hk_state, &mut hk_shutdown).await;
        });
    }

    // Ctrl-C / SIGINT handler
    {
        let sig_shutdown = shutdown_tx.clone();
        tokio::task::spawn_local(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                let _ = sig_shutdown.send(true);
            }
        });
    }

    tracing::info!(
        pid = std::process::id(),
        endpoint = %endpoint,
        shadow_merge = shadow_enabled,
        "agent-git daemon listening"
    );

    serve_ipc(state, shutdown_rx).await
}

#[cfg(unix)]
async fn serve_ipc(state: Rc<DaemonState>, mut shutdown_rx: watch::Receiver<bool>) -> AgResult<()> {
    let sock_path = sock_file_path(&state.repo_ctx.ag_dir);
    if sock_path.exists() {
        let _ = std::fs::remove_file(&sock_path);
    }
    let listener = tokio::net::UnixListener::bind(&sock_path)
        .map_err(|err| AgError::io(format!("binding UDS {}", sock_path.display()), err))?;

    loop {
        match select2(shutdown_rx.changed(), listener.accept()).await {
            Either::Left(_) => {
                if *shutdown_rx.borrow() {
                    break;
                }
            }
            Either::Right(Ok((stream, _addr))) => {
                let client_state = Rc::clone(&state);
                let client_shutdown = shutdown_rx.clone();
                tokio::task::spawn_local(async move {
                    handle_connection(stream, client_state, client_shutdown).await;
                });
            }
            Either::Right(Err(err)) => {
                tracing::warn!(error = %err, "daemon UDS accept error");
            }
        }
    }
    Ok(())
}

#[cfg(windows)]
async fn serve_ipc(state: Rc<DaemonState>, mut shutdown_rx: watch::Receiver<bool>) -> AgResult<()> {
    use tokio::net::windows::named_pipe::ServerOptions;

    let pipe_name = state.endpoint.clone();
    let mut server = ServerOptions::new()
        .first_pipe_instance(true)
        .create(&pipe_name)
        .map_err(|err| AgError::io(format!("creating named pipe `{pipe_name}`"), err))?;

    // Write endpoint marker after pipe is listening so probes never see a half-ready marker.
    std::fs::write(
        sock_file_path(&state.repo_ctx.ag_dir),
        format!("{pipe_name}\n"),
    )
    .map_err(|err| AgError::io("writing .ag/daemon.sock endpoint marker", err))?;

    loop {
        match select2(shutdown_rx.changed(), server.connect()).await {
            Either::Left(_) => {
                if *shutdown_rx.borrow() {
                    break;
                }
            }
            Either::Right(Ok(())) => {
                let connected = server;
                match ServerOptions::new().create(&pipe_name) {
                    Ok(next) => server = next,
                    Err(err) => {
                        tracing::error!(error = %err, "failed to create next pipe instance");
                        break;
                    }
                }
                let client_state = Rc::clone(&state);
                let client_shutdown = shutdown_rx.clone();
                tokio::task::spawn_local(async move {
                    handle_connection(connected, client_state, client_shutdown).await;
                });
            }
            Either::Right(Err(err)) => {
                tracing::warn!(error = %err, "daemon named pipe connect error");
            }
        }
    }
    Ok(())
}

async fn handle_connection<S>(
    stream: S,
    state: Rc<DaemonState>,
    mut shutdown_rx: watch::Receiver<bool>,
) where
    S: AsyncRead + AsyncWrite + Unpin,
{
    state.inc_clients();
    let (read_half, mut write_half) = tokio::io::split(stream);
    let mut reader = BufReader::new(read_half);
    let mut line = String::new();

    loop {
        line.clear();
        let read_res = match select2(shutdown_rx.changed(), reader.read_line(&mut line)).await {
            Either::Left(_) => {
                if *shutdown_rx.borrow() {
                    break;
                }
                continue;
            }
            Either::Right(r) => r,
        };

        let Ok(bytes) = read_res else {
            break;
        };
        if bytes == 0 {
            break;
        }
        state.touch();

        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let req: RpcRequest = match serde_json::from_str(trimmed) {
            Ok(r) => r,
            Err(err) => {
                let resp = RpcResponse {
                    jsonrpc: "2.0".to_string(),
                    id: 0,
                    result: None,
                    error: Some(RpcError {
                        code: -32700,
                        message: format!("invalid JSON-RPC request: {err}"),
                        data: Some(json!({ "exit_code": 2 })),
                    }),
                };
                if write_json_line(&mut write_half, &resp).await.is_err() {
                    break;
                }
                continue;
            }
        };

        // Long-lived live event subscription (`ag bus poll --follow`)
        if req.method == "bus.subscribe" {
            handle_bus_subscribe(&req, &state, &mut write_half, &mut shutdown_rx).await;
            break;
        }

        let resp = dispatch_rpc(&req, &state);
        if write_json_line(&mut write_half, &resp).await.is_err() {
            break;
        }

        if req.method == "daemon.shutdown" {
            let _ = state.shutdown_tx.send(true);
            break;
        }
    }

    state.dec_clients();
}

#[allow(clippy::too_many_lines)]
async fn handle_bus_subscribe<W>(
    req: &RpcRequest,
    state: &DaemonState,
    writer: &mut W,
    shutdown_rx: &mut watch::Receiver<bool>,
) where
    W: AsyncWrite + Unpin,
{
    let since_seq = req
        .params
        .get("since_seq")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let topics: Vec<String> = req
        .params
        .get("topics")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default();

    // Subscribe BEFORE replaying SQLite backlog so no events are missed across the boundary.
    let mut rx = state.broadcast_tx.subscribe();

    let comms_compiled = ag_core::core_compile_features(true, false).comms;
    let backlog = if comms_compiled && state.config.features.comms {
        match state.backend.bus_poll(BusPollRequest {
            since_seq,
            topics: topics.clone(),
            limit: 200,
        }) {
            Ok(poll) => poll.events,
            Err(err) => {
                let resp = error_response(req.id, &err);
                let _ = write_json_line(writer, &resp).await;
                return;
            }
        }
    } else {
        let err = AgError::feature_disabled(
            "comms",
            if comms_compiled {
                DisabledReason::RuntimeConfig
            } else {
                DisabledReason::CompileTime
            },
            "Enable `features.comms = true` to stream bus events.",
        );
        let resp = error_response(req.id, &err);
        let _ = write_json_line(writer, &resp).await;
        return;
    };

    let ack = RpcResponse {
        jsonrpc: "2.0".to_string(),
        id: req.id,
        result: Some(json!({ "subscribed": true })),
        error: None,
    };
    if write_json_line(writer, &ack).await.is_err() {
        return;
    }

    let mut last_sent_seq = since_seq;
    for ev in backlog {
        last_sent_seq = last_sent_seq.max(ev.seq);
        let payload_val: Value = serde_json::from_str(&ev.payload_json)
            .unwrap_or_else(|_| Value::String(ev.payload_json.clone()));
        let notif = RpcNotification {
            jsonrpc: "2.0".to_string(),
            method: "event.notify".to_string(),
            params: json!({
                "seq": ev.seq,
                "topic": ev.topic,
                "sender_session": ev.sender_session,
                "checkpoint_ref": ev.checkpoint_ref,
                "payload": payload_val,
                "created_at": ev.created_at,
            }),
        };
        if write_json_line(writer, &notif).await.is_err() {
            return;
        }
    }

    loop {
        match select2(shutdown_rx.changed(), rx.recv()).await {
            Either::Left(_) => {
                if *shutdown_rx.borrow() {
                    break;
                }
            }
            Either::Right(Ok(notif)) => {
                let ev_seq = notif.params.get("seq").and_then(Value::as_i64).unwrap_or(0);
                if ev_seq > 0 && ev_seq <= last_sent_seq {
                    continue;
                }
                if ev_seq > 0 {
                    last_sent_seq = ev_seq;
                }
                if !topics.is_empty() {
                    let ev_topic = notif
                        .params
                        .get("topic")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if !topics.iter().any(|t| t == ev_topic) {
                        continue;
                    }
                }
                if write_json_line(writer, &notif).await.is_err() {
                    break;
                }
            }
            Either::Right(Err(broadcast::error::RecvError::Lagged(n))) => {
                tracing::warn!(
                    lagged = n,
                    "bus subscriber lagged behind broadcast capacity"
                );
            }
            Either::Right(Err(broadcast::error::RecvError::Closed)) => break,
        }
    }
}

#[allow(clippy::too_many_lines)]
fn dispatch_rpc(req: &RpcRequest, state: &DaemonState) -> RpcResponse {
    let result: AgResult<Value> = match req.method.as_str() {
        "daemon.ping" => to_val(state.status()),
        "daemon.shutdown" => Ok(json!({ "shutting_down": true })),
        "session.start" => from_params::<SessionStartRequest>(&req.params)
            .and_then(|p| state.backend.session_start(p))
            .and_then(to_val),
        "session.list" => {
            let include_all = req
                .params
                .get("include_all")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            state.backend.session_list(include_all).and_then(to_val)
        }
        "session.discard" => str_param(&req.params, "session_id")
            .and_then(|id| state.backend.session_discard(id))
            .and_then(to_val),
        "checkpoint.create" => from_params::<CheckpointCreateRequest>(&req.params).and_then(|p| {
            let sid = p.session_id.clone();
            let ckpt = state.backend.checkpoint_create(p)?;
            if let Some(ref tx) = state.shadow_tx {
                let _ = tx.try_send(sid);
            }
            to_val(ckpt)
        }),
        "checkpoint.list" => str_param(&req.params, "session_id")
            .and_then(|id| state.backend.checkpoint_list(id))
            .and_then(to_val),
        "checkpoint.rollback" => from_params::<CheckpointRollbackRequest>(&req.params)
            .and_then(|p| state.backend.checkpoint_rollback(p))
            .and_then(to_val),
        "verify.run" => from_params::<VerifyRunRequest>(&req.params)
            .and_then(|p| state.backend.verify_run(p))
            .and_then(to_val),
        "session.promote" => from_params::<PromoteRequest>(&req.params)
            .and_then(|p| state.backend.promote(p))
            .and_then(to_val),
        "output.read" => str_param(&req.params, "ref_id").and_then(|ref_id| {
            let offset = usize::try_from(
                req.params
                    .get("offset")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
            )
            .unwrap_or(0);
            let limit = req
                .params
                .get("limit")
                .and_then(Value::as_u64)
                .and_then(|v| usize::try_from(v).ok());
            state
                .backend
                .output_read(ref_id, offset, limit)
                .and_then(to_val)
        }),
        "repo.map" => from_params::<MapOptions>(&req.params)
            .and_then(|p| state.backend.repo_map(p))
            .and_then(to_val),
        "diff.summary" => from_params::<DiffRequest>(&req.params)
            .and_then(|p| state.backend.diff_session(p))
            .and_then(to_val),
        "lease.claim" => from_params::<LeaseClaimRequest>(&req.params).and_then(|p| {
            let session_id = p.session_id.clone();
            let report = state.backend.lease_claim(p)?;
            if !report.overlaps.is_empty() {
                state.notify_synthetic(
                    "LeaseCollision",
                    &session_id,
                    &json!({
                        "session_id": session_id,
                        "overlaps": report.overlaps,
                    }),
                );
            }
            to_val(report)
        }),
        "lease.release" => str_param(&req.params, "session_id").and_then(|sid| {
            let files: Vec<String> = req
                .params
                .get("files")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(ToOwned::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            state.backend.lease_release(sid, &files).and_then(to_val)
        }),
        "lease.list" => {
            let file = req.params.get("file").and_then(Value::as_str);
            state.backend.lease_list(file).and_then(to_val)
        }
        "bus.publish" => from_params::<BusPublishRequest>(&req.params).and_then(|p| {
            let ev = state.backend.bus_publish(p)?;
            state.notify_event(&ev);
            to_val(ev)
        }),
        "bus.poll" => from_params::<BusPollRequest>(&req.params)
            .and_then(|p| state.backend.bus_poll(p))
            .and_then(to_val),
        "ticket.open" => from_params::<TicketOpenRequest>(&req.params)
            .and_then(|p| state.backend.ticket_open(p))
            .and_then(to_val),
        "ticket.reply" => from_params::<TicketReplyRequest>(&req.params)
            .and_then(|p| state.backend.ticket_reply(p))
            .and_then(to_val),
        "ticket.resolve" => str_param(&req.params, "ticket_id").and_then(|id| {
            let note = req.params.get("note").and_then(Value::as_str);
            state.backend.ticket_resolve(id, note).and_then(to_val)
        }),
        "ticket.list" => {
            let status: Option<TicketStatus> = req
                .params
                .get("status")
                .filter(|v| !v.is_null())
                .and_then(|v| serde_json::from_value(v.clone()).ok());
            state.backend.ticket_list(status).and_then(to_val)
        }
        "stats" => {
            let since_s = req
                .params
                .get("since_s")
                .and_then(Value::as_u64)
                .unwrap_or(7 * 86_400);
            state.backend.stats(since_s).and_then(to_val)
        }
        "analyze" => {
            let sid = req.params.get("session_id").and_then(Value::as_str);
            state.backend.analyze(sid).and_then(to_val)
        }
        "shadow.check" => {
            let sid = req.params.get("session_id").and_then(Value::as_str);
            state.backend.check_conflicts(sid).and_then(to_val)
        }
        "workspace.sync" => from_params::<WorkspaceSyncRequest>(&req.params)
            .and_then(|p| state.backend.workspace_sync(p))
            .and_then(to_val),
        other => Err(AgError::Usage {
            message: format!("unknown JSON-RPC method `{other}`"),
        }),
    };

    match result {
        Ok(val) => RpcResponse {
            jsonrpc: "2.0".to_string(),
            id: req.id,
            result: Some(val),
            error: None,
        },
        Err(err) => error_response(req.id, &err),
    }
}

async fn run_shadow_merge_worker(
    state: Rc<DaemonState>,
    mut rx: mpsc::Receiver<String>,
    shutdown_rx: &mut watch::Receiver<bool>,
) {
    loop {
        match select2(shutdown_rx.changed(), rx.recv()).await {
            Either::Left(_) => {
                if *shutdown_rx.borrow() {
                    break;
                }
            }
            Either::Right(Some(sid)) => {
                // Yield briefly so the RPC checkpoint response flushes immediately before checking.
                tokio::task::yield_now().await;
                match state.backend.check_conflicts(Some(&sid)) {
                    Ok(report) => {
                        for conflict in report.conflicts {
                            state.notify_synthetic(
                                "ConflictAlert",
                                "shadow-merge",
                                &json!({
                                    "file": conflict.file_path,
                                    "session_a": conflict.session_a,
                                    "session_b": conflict.session_b,
                                    "symbols": conflict.symbols,
                                    "ticket_id": conflict.ticket_id,
                                }),
                            );
                        }
                    }
                    Err(err) => {
                        tracing::debug!(session_id = %sid, error = %err, "background shadow-merge check skipped/failed");
                    }
                }
            }
            Either::Right(None) => break,
        }
    }
}

async fn run_housekeeping_loop(state: Rc<DaemonState>, shutdown_rx: &mut watch::Receiver<bool>) {
    let mut interval = tokio::time::interval(Duration::from_secs(5));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut tick_count: u64 = 0;

    loop {
        match select2(shutdown_rx.changed(), interval.tick()).await {
            Either::Left(_) => {
                if *shutdown_rx.borrow() {
                    break;
                }
            }
            Either::Right(_) => {
                tick_count = tick_count.saturating_add(1);

                // Every 30s run passive SQLite WAL checkpoint and prune expired output_blobs
                if tick_count.is_multiple_of(6) && state.repo_ctx.db_path.is_file() {
                    if let Ok(store) =
                        Store::open(&state.repo_ctx.db_path, state.config.limits.sqlite_cache_kb)
                    {
                        let _ = store.prune_expired_output_blobs();
                        let _ = store.wal_checkpoint_passive();
                    }
                }

                // Auto-shutdown when idle and zero clients connected
                let idle_limit = state.config.mode.daemon_idle_timeout_s;
                if idle_limit > 0
                    && state.connected_clients.get() == 0
                    && state.last_activity.get().elapsed() >= Duration::from_secs(idle_limit)
                {
                    tracing::info!(
                        idle_timeout_s = idle_limit,
                        "daemon idle timeout reached; shutting down"
                    );
                    let _ = state.shutdown_tx.send(true);
                    break;
                }
            }
        }
    }
}

enum Either<A, B> {
    Left(A),
    Right(B),
}

/// Zero-macro, safe 2-future race helper avoiding `tokio`'s heavy `macros` feature.
async fn select2<A, B, FA, FB>(a: FA, b: FB) -> Either<A, B>
where
    FA: std::future::Future<Output = A>,
    FB: std::future::Future<Output = B>,
{
    let mut a = std::pin::pin!(a);
    let mut b = std::pin::pin!(b);
    std::future::poll_fn(|cx| {
        if let std::task::Poll::Ready(val) = a.as_mut().poll(cx) {
            return std::task::Poll::Ready(Either::Left(val));
        }
        if let std::task::Poll::Ready(val) = b.as_mut().poll(cx) {
            return std::task::Poll::Ready(Either::Right(val));
        }
        std::task::Poll::Pending
    })
    .await
}

async fn write_json_line<W, T>(writer: &mut W, item: &T) -> std::io::Result<()>
where
    W: AsyncWrite + Unpin,
    T: serde::Serialize,
{
    let mut line = serde_json::to_string(item)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
    line.push('\n');
    writer.write_all(line.as_bytes()).await?;
    writer.flush().await
}

fn from_params<T: serde::de::DeserializeOwned>(params: &Value) -> AgResult<T> {
    serde_json::from_value(params.clone()).map_err(|err| AgError::Usage {
        message: format!("invalid JSON-RPC params: {err}"),
    })
}

fn str_param<'a>(params: &'a Value, key: &str) -> AgResult<&'a str> {
    params
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| AgError::Usage {
            message: format!("missing required string parameter `{key}`"),
        })
}

fn to_val<T: serde::Serialize>(value: T) -> AgResult<Value> {
    serde_json::to_value(value).map_err(|err| AgError::Serialization {
        message: err.to_string(),
    })
}

fn error_response(id: u64, err: &AgError) -> RpcResponse {
    let mut data = json!({
        "exit_code": err.exit_code().code(),
        "code": err.exit_code().name(),
    });
    if let Some(hint) = err.hint() {
        data["hint"] = Value::String(hint.to_string());
    }
    if let AgError::FeatureDisabled {
        feature, reason, ..
    } = err
    {
        data["feature"] = Value::String(feature.clone());
        data["reason"] = Value::String(match reason {
            DisabledReason::CompileTime => "compile_time".to_string(),
            DisabledReason::RuntimeConfig => "runtime_config".to_string(),
        });
    }
    RpcResponse {
        jsonrpc: "2.0".to_string(),
        id,
        result: None,
        error: Some(RpcError {
            code: -32000 - i32::from(err.exit_code().code()),
            message: err.to_string(),
            data: Some(data),
        }),
    }
}
