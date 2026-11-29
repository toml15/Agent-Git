//! @ag:role Synchronous in-memory 3-way shadow-merge conflict predictor across active session worktrees.
//! @ag:gotcha Pure in-memory gix/ODB comparison — never mutates refs, worktrees, or commits on disk.

use ag_types::{
    AgResult, Config, Session, ShadowConflict, ShadowMergeReport, TicketOpenRequest, TicketStatus,
};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::ast;
use crate::git;
use crate::repo::RepoContext;
use crate::store::Store;

/// Runs an in-memory 3-way shadow-merge conflict check across all active session worktrees.
///
/// When `focus_session` is `Some(id)`, only checks pairs involving that session.
/// When `features.comms` is enabled (and `comms` feature compiled in), auto-opens a `conflict_ticket`
/// (deduplicated against existing open tickets for the same file/session pair) and publishes a `ConflictAlert` event.
///
/// # Errors
/// Returns [`ag_types::AgError::Git`], [`ag_types::AgError::Io`], or [`ag_types::AgError::Storage`].
#[allow(clippy::too_many_lines)]
pub fn run_shadow_merge_check(
    ctx: &RepoContext,
    config: &Config,
    store: &Store,
    focus_session: Option<&str>,
) -> AgResult<ShadowMergeReport> {
    let span = tracing::info_span!(
        "shadow_merge_check",
        backend = "direct",
        op = "shadow.check",
        focus_session = ?focus_session
    );
    let _enter = span.enter();

    let sessions = store.list_sessions(false)?;
    if sessions.len() < 2 {
        return Ok(ShadowMergeReport {
            sessions_checked: sessions.len(),
            pairs_checked: 0,
            conflicts: Vec::new(),
            tickets_opened: Vec::new(),
            alerts_published: 0,
        });
    }

    // Load changed file bytes relative to each session's base_commit cleanly in-memory.
    let mut snapshots: Vec<(&Session, BTreeMap<String, ChangedFile>)> = Vec::new();
    for session in &sessions {
        let wt_path = Path::new(&session.worktree_path);
        if !wt_path.is_dir() {
            continue;
        }
        let changed = collect_session_changes(ctx, wt_path, &session.base_commit)?;
        snapshots.push((session, changed));
    }

    let use_ast = cfg!(feature = "ast-leases") && config.features.ast_leases;
    let emit_comms = cfg!(feature = "comms") && config.features.comms;
    let existing_open_tickets = if emit_comms {
        store.list_tickets(Some(TicketStatus::Open))?
    } else {
        Vec::new()
    };

    let mut pairs_checked = 0;
    let mut conflicts = Vec::new();
    let mut tickets_opened = Vec::new();
    let mut alerts_published = 0;

    for i in 0..snapshots.len() {
        for j in (i + 1)..snapshots.len() {
            let (sa, changes_a) = &snapshots[i];
            let (sb, changes_b) = &snapshots[j];

            if let Some(focus) = focus_session {
                if sa.id != focus && sb.id != focus {
                    continue;
                }
            }
            pairs_checked += 1;

            for (path, ch_a) in changes_a {
                let Some(ch_b) = changes_b.get(path) else {
                    continue;
                };

                // Identical edit on both sides merges cleanly — no conflict.
                if ch_a.new_bytes == ch_b.new_bytes {
                    continue;
                }

                let symbols = if use_ast {
                    extract_conflicting_symbols(path, ch_a, ch_b)
                } else {
                    Vec::new()
                };

                let mut ticket_id = None;
                if emit_comms {
                    if let Some(existing) =
                        find_existing_open_ticket(&existing_open_tickets, path, &sa.id, &sb.id)
                    {
                        ticket_id = Some(existing.id.clone());
                    } else {
                        let sym_suffix = if symbols.is_empty() {
                            String::new()
                        } else {
                            format!(" (symbols: {})", symbols.join(", "))
                        };
                        let msg = format!(
                            "Shadow-merge detected conflicting edits on `{path}`{sym_suffix} between `{}` and `{}`",
                            sa.id, sb.id
                        );
                        let tkt = store.open_ticket(
                            &TicketOpenRequest {
                                file_path: path.clone(),
                                session_a: sa.id.clone(),
                                session_b: sb.id.clone(),
                                message: msg,
                                max_rounds: None,
                            },
                            config.limits.conflict_ticket_max_rounds,
                        )?;
                        ticket_id = Some(tkt.id.clone());
                        tickets_opened.push(tkt.id.clone());

                        let payload = serde_json::json!({
                            "file": path,
                            "session_a": sa.id,
                            "session_b": sb.id,
                            "ticket_id": tkt.id,
                            "symbols": symbols,
                        })
                        .to_string();
                        store.publish_event("shadow-merge", "ConflictAlert", &payload, None)?;
                        alerts_published += 1;
                    }
                }

                conflicts.push(ShadowConflict {
                    session_a: sa.id.clone(),
                    session_b: sb.id.clone(),
                    file_path: path.clone(),
                    symbols,
                    ticket_id,
                });
            }
        }
    }

    tracing::info!(
        sessions_checked = snapshots.len(),
        pairs_checked,
        conflicts = conflicts.len(),
        tickets_opened = tickets_opened.len(),
        "completed shadow-merge conflict check"
    );

    Ok(ShadowMergeReport {
        sessions_checked: snapshots.len(),
        pairs_checked,
        conflicts,
        tickets_opened,
        alerts_published,
    })
}

struct ChangedFile {
    base_bytes: Option<Vec<u8>>,
    new_bytes: Option<Vec<u8>>,
}

fn collect_session_changes(
    ctx: &RepoContext,
    worktree_path: &Path,
    base_commit: &str,
) -> AgResult<BTreeMap<String, ChangedFile>> {
    let base_blobs = git::read_commit_tree_blobs(&ctx.repo_root, base_commit)?;
    let wt_blobs = git::read_worktree_blobs(worktree_path)?;
    let wt_map: BTreeMap<String, Vec<u8>> =
        wt_blobs.into_iter().map(|b| (b.path, b.bytes)).collect();

    let mut all_paths = BTreeSet::new();
    all_paths.extend(base_blobs.keys().cloned());
    all_paths.extend(wt_map.keys().cloned());

    let mut changes = BTreeMap::new();
    for path in all_paths {
        let base_b = base_blobs.get(&path);
        let new_b = wt_map.get(&path);
        if base_b != new_b {
            changes.insert(
                path,
                ChangedFile {
                    base_bytes: base_b.cloned(),
                    new_bytes: new_b.cloned(),
                },
            );
        }
    }
    Ok(changes)
}

fn extract_conflicting_symbols(path: &str, ch_a: &ChangedFile, ch_b: &ChangedFile) -> Vec<String> {
    let base_s = ch_a
        .base_bytes
        .as_deref()
        .and_then(|b| std::str::from_utf8(b).ok())
        .unwrap_or("");
    let a_s = ch_a
        .new_bytes
        .as_deref()
        .and_then(|b| std::str::from_utf8(b).ok())
        .unwrap_or("");
    let b_s = ch_b
        .new_bytes
        .as_deref()
        .and_then(|b| std::str::from_utf8(b).ok())
        .unwrap_or("");

    let syms_a: BTreeSet<String> = ast::changed_symbols_between(path, base_s, a_s)
        .into_iter()
        .collect();
    let syms_b: BTreeSet<String> = ast::changed_symbols_between(path, base_s, b_s)
        .into_iter()
        .collect();

    let overlap: Vec<String> = syms_a.intersection(&syms_b).cloned().collect();
    if !overlap.is_empty() {
        return overlap;
    }
    syms_a.union(&syms_b).cloned().collect()
}

fn find_existing_open_ticket<'a>(
    tickets: &'a [ag_types::ConflictTicket],
    file_path: &str,
    session_a: &str,
    session_b: &str,
) -> Option<&'a ag_types::ConflictTicket> {
    tickets.iter().find(|t| {
        t.file_path == file_path
            && ((t.session_a == session_a && t.session_b == session_b)
                || (t.session_a == session_b && t.session_b == session_a))
    })
}
