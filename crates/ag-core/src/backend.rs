//! @ag:role `CoordBackend` trait and synchronous `DirectBackend` orchestrating sessions, checkpoints, maps, leases, comms, verify, promote, and analytics.
//! @ag:gotcha Must stay 100% synchronous and enforce compile-time + runtime feature gates (`FeatureDisabled` exit code 6).

use ag_types::ShadowMergeReport;
#[cfg(feature = "repo-map")]
use ag_types::VerifyCommandResult;
use ag_types::{
    new_prefixed_id, AgError, AgResult, AnalyzeReport, BusEvent, BusPollReport, BusPollRequest,
    BusPublishRequest, Checkpoint, CheckpointCreateRequest, CheckpointRollbackReport,
    CheckpointRollbackRequest, Config, ConflictTicket, DiffReport, DiffRequest, Lease,
    LeaseClaimReport, LeaseClaimRequest, LeaseReleaseReport, MapOptions, MapReport,
    OutputSliceReport, PromoteReport, PromoteRequest, RepoMapVerifyMode, Session,
    SessionDiscardReport, SessionStartReport, SessionStartRequest, SessionStatus, StatsReport,
    TicketOpenRequest, TicketReplyRequest, TicketStatus, VerifyReport, VerifyRunRequest,
    VerifyStatus,
};
use ag_types::{WorkspaceSyncReport, WorkspaceSyncRequest};
use std::collections::BTreeMap;
use std::path::PathBuf;

use crate::ensure_feature_enabled;
use crate::git;
use crate::repo::RepoContext;
use crate::store::{current_epoch_ms, Store};
use crate::verify::run_verify_commands;

/// Unified coordination interface implemented by [`DirectBackend`] (standalone) and Phase 3 `DaemonBackend`.
pub trait CoordBackend {
    /// Starts an isolated worktree session on `refs/ag/sessions/<id>`.
    ///
    /// # Errors
    /// Returns [`AgError`] on disabled feature, limit exceeded, Git, or storage error.
    fn session_start(&self, req: SessionStartRequest) -> AgResult<SessionStartReport>;

    /// Lists active sessions (or all historical sessions when `include_all` is `true`).
    ///
    /// # Errors
    /// Returns [`AgError`] on uninitialized repository or storage failure.
    fn session_list(&self, include_all: bool) -> AgResult<Vec<Session>>;

    /// Discards an active session, cleaning up its worktree and session ref.
    ///
    /// # Errors
    /// Returns [`AgError`] if session is missing or cleanup fails.
    fn session_discard(&self, session_id: &str) -> AgResult<SessionDiscardReport>;

    /// Creates an immutable checkpoint snapshot under `refs/ag/checkpoints/<session_id>/<seq>`.
    ///
    /// # Errors
    /// Returns [`AgError`] on disabled feature, missing session, Git, or storage error.
    fn checkpoint_create(&self, req: CheckpointCreateRequest) -> AgResult<Checkpoint>;

    /// Lists all checkpoints recorded for a session in ascending sequence order.
    ///
    /// # Errors
    /// Returns [`AgError`] on storage error or missing session.
    fn checkpoint_list(&self, session_id: &str) -> AgResult<Vec<Checkpoint>>;

    /// Restores a session worktree and session ref to a target checkpoint or base commit.
    ///
    /// # Errors
    /// Returns [`AgError`] if session/checkpoint does not exist or rollback fails.
    fn checkpoint_rollback(
        &self,
        req: CheckpointRollbackRequest,
    ) -> AgResult<CheckpointRollbackReport>;

    /// Executes configured verification commands inside the session worktree and persists full logs.
    ///
    /// # Errors
    /// Returns [`AgError`] on spawn/storage errors; command failures return `Ok(VerifyReport { passed: false, .. })`.
    fn verify_run(&self, req: VerifyRunRequest) -> AgResult<VerifyReport>;

    /// Enforces the verification gate and squashes/applies the session onto the target Git branch.
    ///
    /// # Errors
    /// Returns [`AgError::VerifyFailed`] (`5`), [`AgError::ConflictDetected`] (`4`), or Git/storage errors.
    fn promote(&self, req: PromoteRequest) -> AgResult<PromoteReport>;

    /// Reads a bounded UTF-8 slice of a persisted SQLite `output_blobs` record.
    ///
    /// # Errors
    /// Returns [`AgError::Usage`] if `ref_id` does not exist or [`AgError::Storage`] on DB error.
    fn output_read(
        &self,
        ref_id: &str,
        offset: usize,
        limit: Option<usize>,
    ) -> AgResult<OutputSliceReport>;

    /// Generates, checks, or writes the deterministic repository structure map (`ag map`).
    ///
    /// # Errors
    /// Returns [`AgError::FeatureDisabled`] (`6`) when `repo-map` is disabled, or Git/IO errors.
    fn repo_map(&self, opts: MapOptions) -> AgResult<MapReport>;

    /// Computes an AST-first diff summary for an active session (`ag diff --summary`).
    ///
    /// # Errors
    /// Returns [`AgError`] if session is missing or Git diff fails.
    fn diff_session(&self, req: DiffRequest) -> AgResult<DiffReport>;

    /// Atomically claims file-level or AST symbol-level intent leases (`ag lease claim`).
    ///
    /// # Errors
    /// Returns [`AgError::FeatureDisabled`] (`6`), [`AgError::ConflictDetected`] (`4`), or storage errors.
    fn lease_claim(&self, req: LeaseClaimRequest) -> AgResult<LeaseClaimReport>;

    /// Releases leases held by `session_id` (`ag lease release`).
    ///
    /// # Errors
    /// Returns [`AgError::FeatureDisabled`] (`6`) or storage errors.
    fn lease_release(&self, session_id: &str, files: &[String]) -> AgResult<LeaseReleaseReport>;

    /// Lists active non-expired leases (`ag lease list`).
    ///
    /// # Errors
    /// Returns [`AgError::FeatureDisabled`] (`6`) or storage errors.
    fn lease_list(&self, file_filter: Option<&str>) -> AgResult<Vec<Lease>>;

    /// Publishes an event onto the pull-based SQLite event bus (`ag bus publish`).
    ///
    /// # Errors
    /// Returns [`AgError::FeatureDisabled`] (`6`) when `comms` is disabled or storage errors.
    fn bus_publish(&self, req: BusPublishRequest) -> AgResult<BusEvent>;

    /// Polls cursor-paginated events from the SQLite event bus (`ag bus poll`).
    ///
    /// # Errors
    /// Returns [`AgError::FeatureDisabled`] (`6`) when `comms` is disabled or storage errors.
    fn bus_poll(&self, req: BusPollRequest) -> AgResult<BusPollReport>;

    /// Opens a conflict ticket between two sessions (`ag ticket open`).
    ///
    /// # Errors
    /// Returns [`AgError::FeatureDisabled`] (`6`) when `comms` is disabled or storage errors.
    fn ticket_open(&self, req: TicketOpenRequest) -> AgResult<ConflictTicket>;

    /// Replies to an open conflict ticket (`ag ticket reply`), escalating if `max_rounds` is reached.
    ///
    /// # Errors
    /// Returns [`AgError::FeatureDisabled`] (`6`) when `comms` is disabled or ticket errors.
    fn ticket_reply(&self, req: TicketReplyRequest) -> AgResult<ConflictTicket>;

    /// Marks a conflict ticket resolved (`ag ticket resolve`).
    ///
    /// # Errors
    /// Returns [`AgError::FeatureDisabled`] (`6`) when `comms` is disabled or ticket errors.
    fn ticket_resolve(&self, ticket_id: &str, note: Option<&str>) -> AgResult<ConflictTicket>;

    /// Lists conflict tickets (`ag ticket list`).
    ///
    /// # Errors
    /// Returns [`AgError::FeatureDisabled`] (`6`) when `comms` is disabled or storage errors.
    fn ticket_list(&self, status: Option<TicketStatus>) -> AgResult<Vec<ConflictTicket>>;

    /// Aggregates local efficiency & token-savings telemetry (`ag stats`).
    ///
    /// # Errors
    /// Returns [`AgError::FeatureDisabled`] (`6`) when `analyze` is not compiled in, or storage errors.
    fn stats(&self, since_s: u64) -> AgResult<StatsReport>;

    /// Generates a post-mortem analysis report (`ag analyze [session-id]`).
    ///
    /// # Errors
    /// Returns [`AgError::FeatureDisabled`] (`6`) when `analyze` is not compiled in, or storage errors.
    fn analyze(&self, session_id: Option<&str>) -> AgResult<AnalyzeReport>;

    /// Runs in-memory 3-way shadow-merge conflict checks across active session worktrees (`ag check-conflicts`).
    ///
    /// # Errors
    /// Returns [`AgError::FeatureDisabled`] (`6`) when `shadow-merge` is disabled, or Git/storage errors.
    fn check_conflicts(&self, session_id: Option<&str>) -> AgResult<ShadowMergeReport>;

    /// Merges a peer checkpoint commit into an active session worktree via in-process 3-way tree merge.
    ///
    /// # Errors
    /// Returns [`AgError`] on missing session, invalid ref, or Git/IO failure.
    fn workspace_sync(&self, req: WorkspaceSyncRequest) -> AgResult<WorkspaceSyncReport>;
}

/// Zero-overhead synchronous coordination backend talking directly to `gix` and SQLite WAL.
#[derive(Debug, Clone)]
pub struct DirectBackend {
    repo_ctx: RepoContext,
    config: Config,
}

impl DirectBackend {
    /// Creates a [`DirectBackend`] bound to a discovered repository context and resolved config.
    #[must_use]
    pub const fn new(repo_ctx: RepoContext, config: Config) -> Self {
        Self { repo_ctx, config }
    }

    fn open_initialized_store(&self) -> AgResult<Store> {
        if !self.repo_ctx.db_path.is_file() {
            return Err(AgError::RepoNotInitialized {
                repo_root: self.repo_ctx.repo_root.display().to_string(),
            });
        }
        Store::open(&self.repo_ctx.db_path, self.config.limits.sqlite_cache_kb)
    }

    fn require_active_session(store: &Store, session_id: &str) -> AgResult<Session> {
        let session = store
            .get_session(session_id)?
            .ok_or_else(|| AgError::Usage {
                message: format!("session `{session_id}` not found"),
            })?;
        if session.status != SessionStatus::Active {
            return Err(AgError::Usage {
                message: format!("session `{session_id}` is not active"),
            });
        }
        Ok(session)
    }

    fn ensure_comms_enabled(&self) -> AgResult<()> {
        ensure_feature_enabled(
            "comms",
            cfg!(feature = "comms"),
            self.config.features.comms,
            "features.comms",
            "comms",
        )
    }
}

impl CoordBackend for DirectBackend {
    fn session_start(&self, req: SessionStartRequest) -> AgResult<SessionStartReport> {
        ensure_feature_enabled(
            "worktrees",
            true,
            self.config.features.worktrees,
            "features.worktrees",
            "default",
        )?;

        let store = self.open_initialized_store()?;
        let active_count = store.count_active_sessions()?;
        if active_count >= self.config.limits.max_active_worktrees {
            return Err(AgError::Usage {
                message: format!(
                    "active worktree limit reached ({active_count}/{}); discard or promote an existing session first",
                    self.config.limits.max_active_worktrees
                ),
            });
        }

        let base_commit = match req.base_ref.as_deref() {
            Some(rev) => git::resolve_ref_to_commit(&self.repo_ctx.repo_root, rev)?,
            None => git::head_commit_and_branch(&self.repo_ctx.repo_root)?.0,
        };

        let session_id = new_prefixed_id("ses");
        let span = tracing::info_span!(
            "session_start",
            session_id = %session_id,
            backend = "direct",
            op = "session.start"
        );
        let _enter = span.enter();

        let port_base = store.allocate_port_base()?;
        let (worktree_path, ref_name) =
            git::create_session_worktree(&self.repo_ctx, &session_id, &base_commit)?;

        let now_ms = current_epoch_ms();
        let session = Session {
            id: session_id.clone(),
            agent_id: req.agent_id,
            intent: req.intent,
            base_commit,
            worktree_path: worktree_path.display().to_string(),
            port_base,
            status: SessionStatus::Active,
            model_name: req.model_name,
            created_at: now_ms,
            updated_at: now_ms,
        };

        if let Err(err) = store.insert_session(&session) {
            let _ =
                git::remove_session_worktree(&self.repo_ctx, &session_id, &worktree_path, false);
            return Err(err);
        }

        let mut env = BTreeMap::new();
        env.insert("AG_SESSION_ID".to_string(), session.id.clone());
        env.insert("AG_PORT_BASE".to_string(), session.port_base.to_string());

        tracing::info!(
            session_id = %session.id,
            port_base = session.port_base,
            worktree = %session.worktree_path,
            "started isolated session"
        );

        Ok(SessionStartReport {
            session,
            ref_name,
            env,
        })
    }

    fn session_list(&self, include_all: bool) -> AgResult<Vec<Session>> {
        let span = tracing::info_span!(
            "session_list",
            backend = "direct",
            op = "session.list",
            include_all
        );
        let _enter = span.enter();

        let store = self.open_initialized_store()?;
        store.list_sessions(include_all)
    }

    fn session_discard(&self, session_id: &str) -> AgResult<SessionDiscardReport> {
        let span = tracing::info_span!(
            "session_discard",
            session_id,
            backend = "direct",
            op = "session.discard"
        );
        let _enter = span.enter();

        let store = self.open_initialized_store()?;
        let session = Self::require_active_session(&store, session_id)?;
        let wt_path = PathBuf::from(&session.worktree_path);

        let (worktree_removed, ref_deleted, archived_ref) =
            git::remove_session_worktree(&self.repo_ctx, session_id, &wt_path, true)?;
        store.update_session_status(session_id, SessionStatus::Discarded)?;

        tracing::info!(
            session_id,
            worktree_removed,
            ref_deleted,
            "discarded session"
        );

        Ok(SessionDiscardReport {
            session_id: session_id.to_string(),
            worktree_removed,
            ref_deleted,
            archived_ref,
        })
    }

    fn checkpoint_create(&self, req: CheckpointCreateRequest) -> AgResult<Checkpoint> {
        ensure_feature_enabled(
            "checkpoints",
            true,
            self.config.features.checkpoints,
            "features.checkpoints",
            "default",
        )?;

        let span = tracing::info_span!(
            "checkpoint_create",
            session_id = %req.session_id,
            backend = "direct",
            op = "checkpoint.create"
        );
        let _enter = span.enter();

        let store = self.open_initialized_store()?;
        let session = Self::require_active_session(&store, &req.session_id)?;
        let wt_path = PathBuf::from(&session.worktree_path);

        let parent_commit = store
            .get_latest_checkpoint(&req.session_id)?
            .map_or_else(|| session.base_commit.clone(), |c| c.git_commit);
        let seq = store.next_checkpoint_seq(&req.session_id)?;

        let snapshot = git::create_checkpoint_commit(
            &self.repo_ctx,
            &wt_path,
            &req.session_id,
            seq,
            &parent_commit,
            &req.intent_note,
        )?;

        let checkpoint = Checkpoint {
            id: new_prefixed_id("chk"),
            session_id: req.session_id,
            seq,
            git_commit: snapshot.commit_sha,
            intent_note: req.intent_note,
            files_changed: snapshot.files_changed,
            diff_bytes: snapshot.diff_bytes,
            verify_status: VerifyStatus::Pending,
            verify_log_ref: None,
            created_at: current_epoch_ms(),
        };

        store.insert_checkpoint(&checkpoint)?;
        tracing::info!(
            checkpoint_id = %checkpoint.id,
            seq = checkpoint.seq,
            files_changed = checkpoint.files_changed,
            diff_bytes = checkpoint.diff_bytes,
            "created checkpoint snapshot"
        );

        Ok(checkpoint)
    }

    fn checkpoint_list(&self, session_id: &str) -> AgResult<Vec<Checkpoint>> {
        let span = tracing::info_span!(
            "checkpoint_list",
            session_id,
            backend = "direct",
            op = "checkpoint.list"
        );
        let _enter = span.enter();

        let store = self.open_initialized_store()?;
        if store.get_session(session_id)?.is_none() {
            return Err(AgError::Usage {
                message: format!("session `{session_id}` not found"),
            });
        }
        store.list_checkpoints(session_id)
    }

    fn checkpoint_rollback(
        &self,
        req: CheckpointRollbackRequest,
    ) -> AgResult<CheckpointRollbackReport> {
        ensure_feature_enabled(
            "checkpoints",
            true,
            self.config.features.checkpoints,
            "features.checkpoints",
            "default",
        )?;

        let span = tracing::info_span!(
            "checkpoint_rollback",
            session_id = %req.session_id,
            backend = "direct",
            op = "checkpoint.rollback"
        );
        let _enter = span.enter();

        let store = self.open_initialized_store()?;
        let session = Self::require_active_session(&store, &req.session_id)?;
        let wt_path = PathBuf::from(&session.worktree_path);

        let (target_commit, target_seq) = if req.to_base || req.seq == Some(0) {
            (session.base_commit.clone(), None)
        } else if let Some(ref ckpt_id) = req.checkpoint_id {
            let ckpt = store
                .get_checkpoint_by_id(ckpt_id)?
                .ok_or_else(|| AgError::Usage {
                    message: format!("checkpoint `{ckpt_id}` not found"),
                })?;
            if ckpt.session_id != req.session_id {
                return Err(AgError::Usage {
                    message: format!(
                        "checkpoint `{ckpt_id}` does not belong to session `{}`",
                        req.session_id
                    ),
                });
            }
            (ckpt.git_commit, Some(ckpt.seq))
        } else if let Some(seq) = req.seq {
            let ckpt = store
                .get_checkpoint_by_seq(&req.session_id, seq)?
                .ok_or_else(|| AgError::Usage {
                    message: format!(
                        "checkpoint seq {seq} not found for session `{}`",
                        req.session_id
                    ),
                })?;
            (ckpt.git_commit, Some(ckpt.seq))
        } else {
            match store.get_latest_checkpoint(&req.session_id)? {
                Some(ckpt) => (ckpt.git_commit, Some(ckpt.seq)),
                None => (session.base_commit.clone(), None),
            }
        };

        let files_restored = git::rollback_worktree_to_commit(
            &self.repo_ctx,
            &wt_path,
            &req.session_id,
            &target_commit,
        )?;

        tracing::info!(
            session_id = %req.session_id,
            target_commit = %target_commit,
            files_restored,
            "rolled back session worktree"
        );

        Ok(CheckpointRollbackReport {
            session_id: req.session_id,
            target_commit,
            target_seq,
            files_restored,
        })
    }

    #[allow(clippy::too_many_lines)]
    fn verify_run(&self, req: VerifyRunRequest) -> AgResult<VerifyReport> {
        let store = self.open_initialized_store()?;
        let session = Self::require_active_session(&store, &req.session_id)?;

        let checkpoint_id = if let Some(explicit_id) = req.checkpoint_id {
            let ckpt = store
                .get_checkpoint_by_id(&explicit_id)?
                .ok_or_else(|| AgError::Usage {
                    message: format!("checkpoint `{explicit_id}` not found"),
                })?;
            if ckpt.session_id != req.session_id {
                return Err(AgError::Usage {
                    message: format!(
                        "checkpoint `{explicit_id}` does not belong to session `{}`",
                        req.session_id
                    ),
                });
            }
            Some(ckpt.id)
        } else if let Some(latest) = store.get_latest_checkpoint(&req.session_id)? {
            Some(latest.id)
        } else if self.config.features.checkpoints {
            let auto = self.checkpoint_create(CheckpointCreateRequest {
                session_id: req.session_id.clone(),
                intent_note: "auto-snapshot before verify".to_string(),
            })?;
            Some(auto.id)
        } else {
            None
        };

        #[cfg_attr(not(feature = "repo-map"), allow(unused_mut))]
        let mut report = run_verify_commands(
            &session,
            checkpoint_id.as_deref(),
            req.full_log,
            &self.config,
            &store,
        )?;

        // Optional repo-map drift / annotation check hook (`verify_mode = "off" | "warn" | "strict"`)
        #[cfg(feature = "repo-map")]
        if self.config.features.repo_map
            && self.config.repo_map.verify_mode != RepoMapVerifyMode::Off
        {
            let wt_path = PathBuf::from(&session.worktree_path);
            if let Ok(wt_blobs) = git::read_worktree_blobs(&wt_path) {
                let existing =
                    std::fs::read_to_string(wt_path.join(&self.config.repo_map.output_path)).ok();
                let bundle = crate::map::build_map_bundle(
                    "session",
                    &session.base_commit,
                    &wt_blobs,
                    BTreeMap::new(),
                    Vec::new(),
                    existing.as_deref(),
                    &self.config,
                );
                let missing = bundle.report.missing_annotations;
                let has_missing_required =
                    self.config.repo_map.require_annotations && !missing.is_empty();
                let has_drift = existing.as_ref().is_some_and(|disk| {
                    bundle
                        .files
                        .get(&bundle.report.output_path)
                        .is_some_and(|exp| disk.replace("\r\n", "\n") != exp.replace("\r\n", "\n"))
                });

                if has_missing_required || has_drift {
                    let detail = if has_missing_required {
                        format!(
                            "repo_map check failed: {} tracked source file(s) missing @ag:role ({})",
                            missing.len(),
                            missing.join(", ")
                        )
                    } else {
                        format!(
                            "repo_map drift detected in `{}`",
                            self.config.repo_map.output_path
                        )
                    };

                    if self.config.repo_map.verify_mode == RepoMapVerifyMode::Strict {
                        report.passed = false;
                        if report.failed_command.is_none() {
                            report.failed_command = Some("repo_map.check".to_string());
                        }
                        report.commands_run.push(VerifyCommandResult {
                            command: "repo_map.check".to_string(),
                            exit_code: 5,
                            passed: false,
                            timed_out: false,
                            duration_ms: 0.0,
                        });
                        if report.stderr_tail.is_none() {
                            report.stderr_tail = Some(detail);
                        }
                    } else {
                        tracing::warn!("{detail}");
                    }
                }
            }
        } else {
            tracing::trace!(feature = "repo_map", "skipped disabled verify hook");
        }
        #[cfg(not(feature = "repo-map"))]
        let _ = RepoMapVerifyMode::Off;

        if let Some(ref ckpt_id) = checkpoint_id {
            let status = if report.passed {
                VerifyStatus::Passed
            } else {
                VerifyStatus::Failed
            };
            store.update_checkpoint_verify(ckpt_id, status, report.full_ref.as_deref())?;
        }

        tracing::info!(
            session_id = %req.session_id,
            passed = report.passed,
            duration_ms = report.duration_ms,
            full_ref = ?report.full_ref,
            "verification completed"
        );

        Ok(report)
    }

    fn promote(&self, req: PromoteRequest) -> AgResult<PromoteReport> {
        let span = tracing::info_span!(
            "session_promote",
            session_id = %req.session_id,
            backend = "direct",
            op = "session.promote"
        );
        let _enter = span.enter();

        let mut store = self.open_initialized_store()?;
        let session = Self::require_active_session(&store, &req.session_id)?;

        let verify_status = if !self.config.features.verify_gate || req.skip_verify {
            tracing::trace!(
                feature = "verify_gate",
                "skipped disabled verification gate"
            );
            VerifyStatus::Skipped
        } else {
            let latest = store.get_latest_checkpoint(&req.session_id)?;
            match latest {
                Some(ckpt) if ckpt.verify_status == VerifyStatus::Passed => VerifyStatus::Passed,
                Some(ckpt) => {
                    return Err(AgError::VerifyFailed {
                        message: format!(
                            "cannot promote session `{}`: latest checkpoint #{} has verify_status={:?}; run `ag verify {}` first",
                            req.session_id, ckpt.seq, ckpt.verify_status, req.session_id
                        ),
                    });
                }
                None => {
                    return Err(AgError::VerifyFailed {
                        message: format!(
                            "cannot promote session `{}`: no verified checkpoint found; run `ag verify {}` first",
                            req.session_id, req.session_id
                        ),
                    });
                }
            }
        };

        let target_branch = match req.target_branch {
            Some(branch) => branch,
            None => git::head_commit_and_branch(&self.repo_ctx.repo_root)?
                .1
                .ok_or_else(|| AgError::Usage {
                    message: "host repository is on detached HEAD; specify `--target <branch>`"
                        .to_string(),
                })?,
        };

        let wt_path = PathBuf::from(&session.worktree_path);
        let (promoted_commit, map_updated) = git::promote_session_to_branch(
            &self.repo_ctx,
            &wt_path,
            &session.base_commit,
            &target_branch,
            &req.commit_message,
            Some(&self.config),
        )?;

        let (worktree_removed, _ref_deleted, _archived) =
            git::remove_session_worktree(&self.repo_ctx, &req.session_id, &wt_path, false)?;
        store.update_session_status(&req.session_id, SessionStatus::Promoted)?;
        let _ = store.release_leases(&req.session_id, &[]);

        tracing::info!(
            session_id = %req.session_id,
            target_branch = %target_branch,
            promoted_commit = %promoted_commit,
            worktree_removed,
            map_updated,
            "promoted session onto target branch"
        );

        Ok(PromoteReport {
            session_id: req.session_id,
            target_branch,
            promoted_commit,
            verify_status,
            worktree_removed,
            map_updated,
        })
    }

    fn output_read(
        &self,
        ref_id: &str,
        offset: usize,
        limit: Option<usize>,
    ) -> AgResult<OutputSliceReport> {
        let span = tracing::info_span!(
            "output_read",
            backend = "direct",
            op = "output.read",
            ref_id
        );
        let _enter = span.enter();

        let store = self.open_initialized_store()?;
        store
            .get_output_blob_report(ref_id, offset, limit)?
            .ok_or_else(|| AgError::Usage {
                message: format!("output blob `{ref_id}` not found"),
            })
    }

    fn repo_map(&self, opts: MapOptions) -> AgResult<MapReport> {
        ensure_feature_enabled(
            "repo_map",
            cfg!(feature = "repo-map"),
            self.config.features.repo_map,
            "features.repo_map",
            "repo-map",
        )?;

        #[cfg(feature = "repo-map")]
        {
            let store = if self.repo_ctx.db_path.is_file() {
                Store::open(&self.repo_ctx.db_path, self.config.limits.sqlite_cache_kb).ok()
            } else {
                None
            };
            crate::map::generate_repo_map(&self.repo_ctx, &self.config, store.as_ref(), opts)
        }
        #[cfg(not(feature = "repo-map"))]
        {
            let _ = opts;
            Err(AgError::feature_disabled(
                "repo_map",
                ag_types::DisabledReason::CompileTime,
                "Rebuild `ag` with Cargo feature `repo-map` enabled.",
            ))
        }
    }

    fn diff_session(&self, req: DiffRequest) -> AgResult<DiffReport> {
        let span = tracing::info_span!(
            "diff_session",
            session_id = %req.session_id,
            backend = "direct",
            op = "diff.summary",
            summary_only = req.summary_only
        );
        let _enter = span.enter();

        let store = self.open_initialized_store()?;
        let session = Self::require_active_session(&store, &req.session_id)?;
        let wt_path = PathBuf::from(&session.worktree_path);
        let use_ast = cfg!(feature = "ast-leases") && self.config.features.ast_leases;

        git::diff_session_worktree(
            &self.repo_ctx,
            &req.session_id,
            &wt_path,
            &session.base_commit,
            use_ast,
        )
    }

    fn lease_claim(&self, mut req: LeaseClaimRequest) -> AgResult<LeaseClaimReport> {
        ensure_feature_enabled(
            "leases",
            true,
            self.config.features.leases,
            "features.leases",
            "default",
        )?;

        let span = tracing::info_span!(
            "lease_claim",
            session_id = %req.session_id,
            backend = "direct",
            op = "lease.claim"
        );
        let _enter = span.enter();

        // Graceful downgrade: if ast_leases is disabled, drop symbol granularity to whole-file leases
        let ast_active = cfg!(feature = "ast-leases") && self.config.features.ast_leases;
        if !ast_active && !req.symbols.is_empty() {
            tracing::debug!(
                "ast_leases disabled; downgrading symbol-level claim to file-level lease"
            );
            req.symbols.clear();
        }

        let mut store = self.open_initialized_store()?;
        let _ = Self::require_active_session(&store, &req.session_id)?;
        store.claim_leases(&req)
    }

    fn lease_release(&self, session_id: &str, files: &[String]) -> AgResult<LeaseReleaseReport> {
        ensure_feature_enabled(
            "leases",
            true,
            self.config.features.leases,
            "features.leases",
            "default",
        )?;

        let span = tracing::info_span!(
            "lease_release",
            session_id,
            backend = "direct",
            op = "lease.release"
        );
        let _enter = span.enter();

        let mut store = self.open_initialized_store()?;
        let released_count = store.release_leases(session_id, files)?;
        Ok(LeaseReleaseReport {
            session_id: session_id.to_string(),
            released_count,
        })
    }

    fn lease_list(&self, file_filter: Option<&str>) -> AgResult<Vec<Lease>> {
        ensure_feature_enabled(
            "leases",
            true,
            self.config.features.leases,
            "features.leases",
            "default",
        )?;

        let span = tracing::info_span!("lease_list", backend = "direct", op = "lease.list");
        let _enter = span.enter();

        let store = self.open_initialized_store()?;
        store.list_active_leases(file_filter)
    }

    fn bus_publish(&self, req: BusPublishRequest) -> AgResult<BusEvent> {
        self.ensure_comms_enabled()?;

        let span = tracing::info_span!(
            "bus_publish",
            session_id = %req.session_id,
            backend = "direct",
            op = "bus.publish",
            topic = %req.topic
        );
        let _enter = span.enter();

        // Validate payload is valid JSON
        let _: serde_json::Value =
            serde_json::from_str(&req.payload_json).map_err(|err| AgError::Usage {
                message: format!("invalid JSON payload for `ag bus publish`: {err}"),
            })?;

        let store = self.open_initialized_store()?;
        store.publish_event(
            &req.session_id,
            &req.topic,
            &req.payload_json,
            req.checkpoint_ref.as_deref(),
        )
    }

    fn bus_poll(&self, req: BusPollRequest) -> AgResult<BusPollReport> {
        self.ensure_comms_enabled()?;

        let span = tracing::info_span!(
            "bus_poll",
            backend = "direct",
            op = "bus.poll",
            since_seq = req.since_seq
        );
        let _enter = span.enter();

        let store = self.open_initialized_store()?;
        store.poll_events(req.since_seq, &req.topics, req.limit)
    }

    fn ticket_open(&self, req: TicketOpenRequest) -> AgResult<ConflictTicket> {
        self.ensure_comms_enabled()?;

        let span = tracing::info_span!(
            "ticket_open",
            backend = "direct",
            op = "ticket.open",
            file = %req.file_path
        );
        let _enter = span.enter();

        let store = self.open_initialized_store()?;
        store.open_ticket(&req, self.config.limits.conflict_ticket_max_rounds)
    }

    fn ticket_reply(&self, req: TicketReplyRequest) -> AgResult<ConflictTicket> {
        self.ensure_comms_enabled()?;

        let span = tracing::info_span!(
            "ticket_reply",
            backend = "direct",
            op = "ticket.reply",
            ticket_id = %req.ticket_id
        );
        let _enter = span.enter();

        let mut store = self.open_initialized_store()?;
        store.reply_ticket(&req)
    }

    fn ticket_resolve(&self, ticket_id: &str, note: Option<&str>) -> AgResult<ConflictTicket> {
        self.ensure_comms_enabled()?;

        let span = tracing::info_span!(
            "ticket_resolve",
            backend = "direct",
            op = "ticket.resolve",
            ticket_id
        );
        let _enter = span.enter();

        let mut store = self.open_initialized_store()?;
        store.resolve_ticket(ticket_id, note)
    }

    fn ticket_list(&self, status: Option<TicketStatus>) -> AgResult<Vec<ConflictTicket>> {
        self.ensure_comms_enabled()?;

        let span = tracing::info_span!("ticket_list", backend = "direct", op = "ticket.list");
        let _enter = span.enter();

        let store = self.open_initialized_store()?;
        store.list_tickets(status)
    }

    fn stats(&self, since_s: u64) -> AgResult<StatsReport> {
        ensure_feature_enabled(
            "analyze",
            cfg!(feature = "analyze"),
            true,
            "features.metrics_collection",
            "analyze",
        )?;

        #[cfg(feature = "analyze")]
        {
            let store = self.open_initialized_store()?;
            crate::analytics::compute_stats(&self.repo_ctx, &store, since_s)
        }
        #[cfg(not(feature = "analyze"))]
        {
            let _ = since_s;
            Err(AgError::feature_disabled(
                "analyze",
                ag_types::DisabledReason::CompileTime,
                "Rebuild `ag` with Cargo feature `analyze` enabled.",
            ))
        }
    }

    fn analyze(&self, session_id: Option<&str>) -> AgResult<AnalyzeReport> {
        ensure_feature_enabled(
            "analyze",
            cfg!(feature = "analyze"),
            true,
            "features.metrics_collection",
            "analyze",
        )?;

        #[cfg(feature = "analyze")]
        {
            let store = self.open_initialized_store()?;
            crate::analytics::compute_analyze(&store, session_id)
        }
        #[cfg(not(feature = "analyze"))]
        {
            let _ = session_id;
            Err(AgError::feature_disabled(
                "analyze",
                ag_types::DisabledReason::CompileTime,
                "Rebuild `ag` with Cargo feature `analyze` enabled.",
            ))
        }
    }

    fn check_conflicts(&self, session_id: Option<&str>) -> AgResult<ShadowMergeReport> {
        ensure_feature_enabled(
            "shadow_merge",
            cfg!(feature = "shadow-merge"),
            self.config.features.shadow_merge,
            "features.shadow_merge",
            "shadow-merge",
        )?;

        #[cfg(feature = "shadow-merge")]
        {
            let store = self.open_initialized_store()?;
            crate::shadow::run_shadow_merge_check(&self.repo_ctx, &self.config, &store, session_id)
        }
        #[cfg(not(feature = "shadow-merge"))]
        {
            let _ = session_id;
            Err(AgError::feature_disabled(
                "shadow_merge",
                ag_types::DisabledReason::CompileTime,
                "Rebuild `ag` with Cargo feature `shadow-merge` enabled.",
            ))
        }
    }

    fn workspace_sync(&self, req: WorkspaceSyncRequest) -> AgResult<WorkspaceSyncReport> {
        let span = tracing::info_span!(
            "workspace_sync",
            session_id = %req.session_id,
            backend = "direct",
            op = "workspace.sync",
            peer_ref = %req.peer_checkpoint_ref
        );
        let _enter = span.enter();

        let store = self.open_initialized_store()?;
        let session = Self::require_active_session(&store, &req.session_id)?;
        let wt_path = PathBuf::from(&session.worktree_path);

        let (peer_commit, merged_cleanly, files_updated, conflicts) = git::sync_worktree_with_peer(
            &self.repo_ctx,
            &req.session_id,
            &wt_path,
            &session.base_commit,
            &req.peer_checkpoint_ref,
        )?;

        tracing::info!(
            session_id = %req.session_id,
            peer_commit = %peer_commit,
            merged_cleanly,
            files_updated,
            conflicts = conflicts.len(),
            "synced session worktree with peer checkpoint"
        );

        Ok(WorkspaceSyncReport {
            session_id: req.session_id,
            peer_commit,
            merged_cleanly,
            files_updated,
            conflicts,
        })
    }
}
