//! @ag:role `CoordBackend` trait and synchronous `DirectBackend` orchestrating sessions, checkpoints, verify, and promote.
//! @ag:gotcha Must stay 100% synchronous and enforce runtime feature gates (`FeatureDisabled` exit code 6).

use ag_types::{
    new_prefixed_id, AgError, AgResult, Checkpoint, CheckpointCreateRequest,
    CheckpointRollbackReport, CheckpointRollbackRequest, Config, OutputSliceReport, PromoteReport,
    PromoteRequest, Session, SessionDiscardReport, SessionStartReport, SessionStartRequest,
    SessionStatus, VerifyReport, VerifyRunRequest, VerifyStatus,
};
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
            // Roll back created worktree on DB insert failure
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
            // Default: roll back to the latest checkpoint if one exists, otherwise session base commit.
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

    fn verify_run(&self, req: VerifyRunRequest) -> AgResult<VerifyReport> {
        let store = self.open_initialized_store()?;
        let session = Self::require_active_session(&store, &req.session_id)?;

        // Resolve checkpoint to attach verify_status and verify_log_ref to (create implicit snapshot if none exists).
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

        let report = run_verify_commands(
            &session,
            checkpoint_id.as_deref(),
            req.full_log,
            &self.config,
            &store,
        )?;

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

        let store = self.open_initialized_store()?;
        let session = Self::require_active_session(&store, &req.session_id)?;

        // Enforce verification gate unless disabled in config or explicitly skipped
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
        let promoted_commit = git::promote_session_to_branch(
            &self.repo_ctx,
            &wt_path,
            &session.base_commit,
            &target_branch,
            &req.commit_message,
        )?;

        let (worktree_removed, _ref_deleted, _archived) =
            git::remove_session_worktree(&self.repo_ctx, &req.session_id, &wt_path, false)?;
        store.update_session_status(&req.session_id, SessionStatus::Promoted)?;

        tracing::info!(
            session_id = %req.session_id,
            target_branch = %target_branch,
            promoted_commit = %promoted_commit,
            worktree_removed,
            "promoted session onto target branch"
        );

        Ok(PromoteReport {
            session_id: req.session_id,
            target_branch,
            promoted_commit,
            verify_status,
            worktree_removed,
            map_updated: false,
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
}
