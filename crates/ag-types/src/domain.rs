//! @ag:role Core domain entities shared across storage, backend, CLI, daemon, and MCP layers.
//! @ag:gotcha All timestamps use Unix epoch milliseconds (i64); IDs use prefixed ULID strings.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use crate::config::ConfigEntry;

/// Generates a sortable prefixed ULID identifier (e.g. `out_01J...`, `ses_01J...`).
#[must_use]
pub fn new_prefixed_id(prefix: &str) -> String {
    format!("{prefix}_{}", ulid::Ulid::new())
}

/// Lifecycle state of an agent session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionStatus {
    Active,
    Promoted,
    Discarded,
}

/// An isolated agent session backed by a Git worktree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    pub id: String,
    pub agent_id: String,
    pub intent: String,
    pub base_commit: String,
    pub worktree_path: String,
    pub port_base: u16,
    pub status: SessionStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_name: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// Verification gate status for a checkpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerifyStatus {
    Pending,
    Passed,
    Failed,
    Skipped,
}

/// An immutable speculative checkpoint commit for a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checkpoint {
    pub id: String,
    pub session_id: String,
    pub seq: u32,
    pub git_commit: String,
    pub intent_note: String,
    pub files_changed: u32,
    pub diff_bytes: u64,
    pub verify_status: VerifyStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verify_log_ref: Option<String>,
    pub created_at: i64,
}

/// File-level or AST symbol-level intent lease held by a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lease {
    pub id: String,
    pub session_id: String,
    pub file_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub symbol_name: Option<String>,
    pub intent: String,
    pub acquired_at: i64,
    pub expires_at: i64,
}

/// Structured event published to the agent coordination event bus.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BusEvent {
    pub seq: i64,
    pub topic: String,
    pub sender_session: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checkpoint_ref: Option<String>,
    pub payload_json: String,
    pub created_at: i64,
}

/// Resolution state of a multi-agent conflict ticket.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TicketStatus {
    Open,
    Resolved,
    Escalated,
}

/// Conflict ticket tracking overlapping work between two sessions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConflictTicket {
    pub id: String,
    pub file_path: String,
    pub session_a: String,
    pub session_b: String,
    pub status: TicketStatus,
    pub rounds_used: u32,
    pub max_rounds: u32,
    pub messages_json: String,
    pub created_at: i64,
    pub updated_at: i64,
}

/// Metadata pointer for a persisted large output blob in SQLite.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputBlobRef {
    pub id: String,
    pub command: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub byte_len: usize,
    pub created_at: i64,
    pub expires_at: i64,
}

/// Compact deterministic repository map payload (populated in Phase 2).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoMap {
    pub branch: String,
    pub head: String,
    pub files: Vec<RepoMapFile>,
    pub ignored_groups: BTreeMap<String, usize>,
    pub active_leases: Vec<Lease>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub manual_flows: Option<String>,
}

/// Single file entry within a deterministic [`RepoMap`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoMapFile {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gotcha: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub symbols: Vec<String>,
}

/// Compile-time feature flags enabled in the running binary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[allow(clippy::struct_excessive_bools)]
pub struct CompileFeatures {
    pub daemon: bool,
    pub comms: bool,
    pub mcp: bool,
    pub ast_leases: bool,
    pub shadow_merge: bool,
    pub analyze: bool,
    pub repo_map: bool,
}

/// Outcome of `ag init`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InitReport {
    pub repo_root: String,
    pub ag_dir: String,
    pub db_path: String,
    pub config_path: String,
    pub exclude_path: String,
    pub schema_version: u32,
    pub created_ag_dir: bool,
    pub created_config: bool,
    pub updated_exclude: bool,
    pub migrations_applied: Vec<u32>,
}

/// Severity of an individual `ag doctor` diagnostic check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    Ok,
    Warn,
    Fail,
    Skipped,
}

/// Single diagnostic check item emitted by `ag doctor`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoctorCheck {
    pub name: String,
    pub status: CheckStatus,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

/// Full report returned by `ag doctor [--config] [--fix]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoctorReport {
    pub healthy: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo_root: Option<String>,
    pub compile_features: CompileFeatures,
    pub checks: Vec<DoctorCheck>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fixes_applied: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config: Option<Vec<ConfigEntry>>,
}

/// Request payload for starting a new isolated agent session (`ag session start`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionStartRequest {
    pub agent_id: String,
    pub intent: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_ref: Option<String>,
}

/// Result returned by `ag session start`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionStartReport {
    pub session: Session,
    pub ref_name: String,
    pub env: BTreeMap<String, String>,
}

/// Result returned by `ag session discard`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionDiscardReport {
    pub session_id: String,
    pub worktree_removed: bool,
    pub ref_deleted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub archived_ref: Option<String>,
}

/// Request payload for creating a speculative checkpoint (`ag checkpoint create`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointCreateRequest {
    pub session_id: String,
    pub intent_note: String,
}

/// Request payload for rolling back a session worktree (`ag checkpoint rollback`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointRollbackRequest {
    pub session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seq: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checkpoint_id: Option<String>,
    pub to_base: bool,
}

/// Result returned by `ag checkpoint rollback`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointRollbackReport {
    pub session_id: String,
    pub target_commit: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_seq: Option<u32>,
    pub files_restored: u32,
}

/// Request payload for executing configured verification checks (`ag verify`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyRunRequest {
    pub session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checkpoint_id: Option<String>,
    pub full_log: bool,
}

/// Execution result of a single configured verification command.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VerifyCommandResult {
    pub command: String,
    pub exit_code: i32,
    pub passed: bool,
    pub timed_out: bool,
    pub duration_ms: f64,
}

/// Aggregated verification report returned by `ag verify`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VerifyReport {
    pub session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checkpoint_id: Option<String>,
    pub passed: bool,
    pub duration_ms: f64,
    pub commands_run: Vec<VerifyCommandResult>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failed_command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stderr_tail: Option<String>,
    pub truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub full_ref: Option<String>,
}

/// Request payload for promoting a verified session onto a target Git branch (`ag promote`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromoteRequest {
    pub session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_branch: Option<String>,
    pub commit_message: String,
    pub skip_verify: bool,
}

/// Result returned by `ag promote`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromoteReport {
    pub session_id: String,
    pub target_branch: String,
    pub promoted_commit: String,
    pub verify_status: VerifyStatus,
    pub worktree_removed: bool,
    pub map_updated: bool,
}

/// Bounded slice of a persisted SQLite `output_blobs` record (`ag output <ref_id>`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputSliceReport {
    pub ref_id: String,
    pub command: String,
    pub total_bytes: usize,
    pub offset: usize,
    pub returned_bytes: usize,
    pub eof: bool,
    pub content: String,
}
