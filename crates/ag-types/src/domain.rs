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

/// Options controlling `ag map` generation and drift checking.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MapOptions {
    pub write: bool,
    pub check: bool,
    pub include_leases: bool,
}

/// Output report returned by `ag map [--write] [--check]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MapReport {
    pub map: RepoMap,
    pub output_path: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub wrote_files: Vec<String>,
    pub drift_detected: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing_annotations: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub split_files: Vec<String>,
    pub total_tracked_files: usize,
}

/// Request payload for claiming file-level or symbol-level intent leases (`ag lease claim`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeaseClaimRequest {
    pub session_id: String,
    pub files: Vec<String>,
    #[serde(default)]
    pub symbols: Vec<String>,
    pub intent: String,
    pub ttl_s: u64,
    pub strict: bool,
}

/// Contextual warning describing an overlapping active lease held by a peer session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeaseOverlap {
    pub lease_id: String,
    pub session_id: String,
    pub file_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub symbol_name: Option<String>,
    pub intent: String,
    pub expires_at: i64,
}

/// Result returned by `ag lease claim`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeaseClaimReport {
    pub granted: bool,
    pub leases: Vec<Lease>,
    #[serde(default)]
    pub overlaps: Vec<LeaseOverlap>,
}

/// Result returned by `ag lease release`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeaseReleaseReport {
    pub session_id: String,
    pub released_count: usize,
}

/// Request payload for `ag diff <session_id> [--summary]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffRequest {
    pub session_id: String,
    pub summary_only: bool,
}

/// Per-file diff summary with optional AST-extracted changed symbols.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffFileSummary {
    pub path: String,
    pub status: String,
    pub diff_bytes: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed_symbols: Vec<String>,
}

/// AST-first diff summary report returned by `ag diff`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffReport {
    pub session_id: String,
    pub base_commit: String,
    pub files_changed: u32,
    pub diff_bytes: u64,
    pub ast_enabled: bool,
    pub files: Vec<DiffFileSummary>,
}

/// Request payload for `ag bus publish`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BusPublishRequest {
    pub session_id: String,
    pub topic: String,
    pub payload_json: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checkpoint_ref: Option<String>,
}

/// Request payload for `ag bus poll`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BusPollRequest {
    pub since_seq: i64,
    #[serde(default)]
    pub topics: Vec<String>,
    pub limit: usize,
}

/// Cursor-paginated event poll result returned by `ag bus poll`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BusPollReport {
    pub events: Vec<BusEvent>,
    pub latest_seq: i64,
    pub truncated: bool,
}

/// Single round message recorded inside a [`ConflictTicket`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TicketMessage {
    pub round: u32,
    pub sender_session: String,
    pub message: String,
    pub created_at: i64,
}

/// Request payload for `ag ticket open`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TicketOpenRequest {
    pub file_path: String,
    pub session_a: String,
    pub session_b: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_rounds: Option<u32>,
}

/// Request payload for `ag ticket reply`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TicketReplyRequest {
    pub ticket_id: String,
    pub sender_session: String,
    pub message: String,
}

/// Single telemetry metric row inserted into SQLite `metrics` when `metrics_collection = true`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MetricRecord {
    pub command: String,
    pub backend: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub duration_us: u64,
    pub exit_code: i32,
    pub output_bytes: u64,
    pub raw_est_bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extra_json: Option<String>,
}

/// Latency percentile aggregation per `(command, backend)`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CommandLatencyStats {
    pub command: String,
    pub backend: String,
    pub count: u64,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub max_ms: f64,
}

/// Measured output byte and token-savings aggregation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TokenSavingsStats {
    pub total_output_bytes: u64,
    pub total_raw_est_bytes: u64,
    pub saved_bytes: u64,
    pub saved_tokens_est: u64,
    pub savings_pct: f64,
    pub truncation_events: u64,
}

/// Compact efficiency & performance telemetry report returned by `ag stats`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StatsReport {
    pub since_s: u64,
    pub total_commands: u64,
    pub latency_by_command: Vec<CommandLatencyStats>,
    pub total_checkpoints: u64,
    pub sessions_promoted: u64,
    pub sessions_discarded: u64,
    pub sessions_active: u64,
    pub promotion_rate_pct: f64,
    pub rollback_events: u64,
    pub db_bytes: u64,
    pub wal_bytes: u64,
    pub token_savings: TokenSavingsStats,
}

/// File-level contention hotspot observed across leases and conflict tickets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HotspotEntry {
    pub file_path: String,
    pub claim_count: u64,
    pub ticket_count: u64,
}

/// Post-mortem analysis report returned by `ag analyze [session-id]`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AnalyzeReport {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub phase_ms: BTreeMap<String, f64>,
    pub hotspots: Vec<HotspotEntry>,
    pub verify_runs: u64,
    pub verify_failures: u64,
    pub bus_events_count: u64,
    pub tickets_open: u64,
    pub tickets_resolved: u64,
    pub tickets_escalated: u64,
}

/// Single overlapping file conflict detected across two active session worktrees.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShadowConflict {
    pub session_a: String,
    pub session_b: String,
    pub file_path: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub symbols: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ticket_id: Option<String>,
}

/// Result of running in-memory 3-way shadow-merge conflict checks across active sessions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShadowMergeReport {
    pub sessions_checked: usize,
    pub pairs_checked: usize,
    pub conflicts: Vec<ShadowConflict>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tickets_opened: Vec<String>,
    pub alerts_published: usize,
}

/// Live status information returned by `ag daemon status` and `daemon.ping`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonStatusReport {
    pub running: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    pub endpoint: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uptime_s: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connected_clients: Option<u64>,
    pub shadow_merge_enabled: bool,
    pub idle_timeout_s: u64,
}

/// Result returned by `ag daemon start` or `ag daemon stop`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonActionReport {
    pub action: String,
    pub running: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    pub endpoint: String,
    pub message: String,
}

/// Request payload for syncing a session worktree with a peer checkpoint (`ag session sync` / MCP `workspace_sync`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceSyncRequest {
    pub session_id: String,
    pub peer_checkpoint_ref: String,
}

/// Result returned by `workspace_sync` / `ag session sync`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceSyncReport {
    pub session_id: String,
    pub peer_commit: String,
    pub merged_cleanly: bool,
    pub files_updated: u32,
    #[serde(default)]
    pub conflicts: Vec<String>,
}
