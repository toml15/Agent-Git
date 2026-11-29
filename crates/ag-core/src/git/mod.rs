//! @ag:role Pure-Rust gix engine for linked worktrees, checkpoint snapshots, rollbacks, diffs, and branch promotion.
//! @ag:gotcha Zero `git` shell-outs; all ODB, tree, commit, index, and ref mutations run in-process via gix.

use ag_types::{AgError, AgResult, Config, DiffFileSummary, DiffReport};
use gix::bstr::BString;
use gix::objs::tree::{Entry, EntryKind, EntryMode};
use gix::objs::{Commit, Tree};
use gix::refs::transaction::PreviousValue;
use gix::ObjectId;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::ast;
use crate::repo::RepoContext;

/// Flattened map of repo-relative POSIX paths to Git tree entry mode + object ID.
type TreeMap = BTreeMap<String, (EntryMode, ObjectId)>;

/// Tracked file snapshot (POSIX repo-relative path + raw UTF-8/binary bytes) read via `gix`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileBlobSnapshot {
    pub path: String,
    pub bytes: Vec<u8>,
}

/// Result of creating a checkpoint snapshot commit in-process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotResult {
    pub commit_sha: String,
    pub ref_name: String,
    pub files_changed: u32,
    pub diff_bytes: u64,
}

/// Returns the current `HEAD` commit SHA and optional short branch name (e.g. `"main"`).
///
/// # Errors
/// Returns [`AgError::Git`] if `HEAD` cannot be resolved (e.g. unborn repository with no commits).
pub fn head_commit_and_branch(repo_root: &Path) -> AgResult<(String, Option<String>)> {
    let repo = open_repo_fast(repo_root)?;
    let head = repo.head().map_err(map_gix_err)?;
    let branch = head.referent_name().and_then(|name| {
        name.as_bstr()
            .to_string()
            .strip_prefix("refs/heads/")
            .map(ToOwned::to_owned)
    });
    let commit_id = head.into_peeled_id().map_err(map_gix_err)?;
    Ok((commit_id.detach().to_string(), branch))
}

/// Resolves a revision spec (e.g. `HEAD`, branch name, or SHA) to a 40-char commit SHA.
///
/// # Errors
/// Returns [`AgError::Git`] if the revision cannot be resolved to a commit.
pub fn resolve_ref_to_commit(repo_root: &Path, rev: &str) -> AgResult<String> {
    let repo = open_repo_fast(repo_root)?;
    let spec = repo.rev_parse_single(rev).map_err(map_gix_err)?;
    let commit = spec
        .object()
        .map_err(map_gix_err)?
        .peel_to_commit()
        .map_err(map_gix_err)?;
    Ok(commit.id().detach().to_string())
}

/// Creates an isolated linked Git worktree at `.ag/worktrees/<session_id>/` on `refs/ag/sessions/<session_id>`.
///
/// Uses Git's standard `gitrepository-layout(5)` linked-worktree layout and materializes files + index via `gix`
/// with zero `git` subprocess spawns.
///
/// # Errors
/// Returns [`AgError::Git`] or [`AgError::Io`] on ref, ODB, or filesystem failure.
pub fn create_session_worktree(
    ctx: &RepoContext,
    session_id: &str,
    base_commit: &str,
) -> AgResult<(PathBuf, String)> {
    let repo = open_repo(&ctx.repo_root)?;
    let base_oid = parse_oid(base_commit)?;
    let base_tree_id = commit_tree_id(&repo, base_oid)?;

    let ref_name = format!("refs/ag/sessions/{session_id}");
    repo.reference(
        ref_name.as_str(),
        base_oid,
        PreviousValue::Any,
        format!("ag session start {session_id}"),
    )
    .map_err(map_gix_err)?;

    let worktree_path = ctx.ag_dir.join("worktrees").join(session_id);
    std::fs::create_dir_all(&worktree_path).map_err(|err| {
        AgError::io(
            format!("creating worktree dir {}", worktree_path.display()),
            err,
        )
    })?;

    // Standard Git linked-worktree admin metadata under `<common_dir>/worktrees/<session_id>/`
    let admin_dir = ctx.common_dir.join("worktrees").join(session_id);
    std::fs::create_dir_all(&admin_dir).map_err(|err| {
        AgError::io(
            format!("creating worktree admin dir {}", admin_dir.display()),
            err,
        )
    })?;

    let wt_git_file = worktree_path.join(".git");
    std::fs::write(
        admin_dir.join("gitdir"),
        format!("{}\n", to_git_path(&wt_git_file)),
    )
    .map_err(|err| AgError::io("writing worktree gitdir", err))?;
    std::fs::write(admin_dir.join("commondir"), "../..\n")
        .map_err(|err| AgError::io("writing worktree commondir", err))?;
    std::fs::write(admin_dir.join("HEAD"), format!("ref: {ref_name}\n"))
        .map_err(|err| AgError::io("writing worktree HEAD", err))?;
    std::fs::write(
        &wt_git_file,
        format!("gitdir: {}\n", to_git_path(&admin_dir)),
    )
    .map_err(|err| AgError::io("writing worktree .git pointer", err))?;

    // Materialize base tree into worktree and write matching Git index
    let target_map = flatten_tree(&repo, base_tree_id)?;
    materialize_tree(&repo, &worktree_path, &target_map, false)?;
    write_index_from_tree(&repo, base_tree_id, &admin_dir.join("index"))?;

    Ok((worktree_path, ref_name))
}

/// Removes a session's linked worktree, admin metadata, and ephemeral `refs/ag/sessions/<id>` ref.
///
/// Optionally records `refs/ag/archive/<id>` pointing to the last session commit before deleting the active ref.
///
/// # Errors
/// Returns [`AgError::Git`] or [`AgError::Io`] if cleanup fails.
pub fn remove_session_worktree(
    ctx: &RepoContext,
    session_id: &str,
    worktree_path: &Path,
    keep_archive: bool,
) -> AgResult<(bool, bool, Option<String>)> {
    let repo = open_repo(&ctx.repo_root)?;
    let ref_name = format!("refs/ag/sessions/{session_id}");
    let mut archived_ref = None;
    let mut ref_deleted = false;

    if let Some(mut r) = repo
        .try_find_reference(ref_name.as_str())
        .map_err(map_gix_err)?
    {
        if keep_archive {
            if let Ok(peeled) = r.peel_to_id_in_place() {
                let archive_name = format!("refs/ag/archive/{session_id}");
                repo.reference(
                    archive_name.as_str(),
                    peeled.detach(),
                    PreviousValue::Any,
                    format!("ag archive session {session_id}"),
                )
                .map_err(map_gix_err)?;
                archived_ref = Some(archive_name);
            }
        }
        r.delete().map_err(map_gix_err)?;
        ref_deleted = true;
    }

    let worktree_removed = if worktree_path.exists() {
        std::fs::remove_dir_all(worktree_path).map_err(|err| {
            AgError::io(
                format!("removing worktree {}", worktree_path.display()),
                err,
            )
        })?;
        true
    } else {
        false
    };

    let admin_dir = ctx.common_dir.join("worktrees").join(session_id);
    if admin_dir.exists() {
        std::fs::remove_dir_all(&admin_dir).map_err(|err| {
            AgError::io(
                format!("removing worktree admin dir {}", admin_dir.display()),
                err,
            )
        })?;
    }

    Ok((worktree_removed, ref_deleted, archived_ref))
}

/// Creates an immutable checkpoint snapshot commit under `refs/ag/checkpoints/<session_id>/<seq:04>`.
///
/// # Errors
/// Returns [`AgError::Git`] or [`AgError::Io`] if snapshotting, diffing, or ref update fails.
pub fn create_checkpoint_commit(
    ctx: &RepoContext,
    worktree_path: &Path,
    session_id: &str,
    seq: u32,
    parent_commit: &str,
    intent_note: &str,
) -> AgResult<SnapshotResult> {
    let repo = open_repo(&ctx.repo_root)?;
    let parent_oid = parse_oid(parent_commit)?;
    let parent_tree_id = commit_tree_id(&repo, parent_oid)?;
    let parent_map = flatten_tree(&repo, parent_tree_id)?;

    let new_map = snapshot_worktree_to_map(&repo, worktree_path)?;
    let new_tree_id = write_tree_from_map(&repo, &new_map)?;
    let (files_changed, diff_bytes) = compute_tree_diff_stats(&repo, &parent_map, &new_map)?;

    let sig = resolve_signature(&repo);
    let commit_obj = Commit {
        tree: new_tree_id,
        parents: std::iter::once(parent_oid).collect(),
        author: sig.clone(),
        committer: sig,
        encoding: None,
        message: BString::from(format!("ag checkpoint #{seq:04}: {intent_note}\n")),
        extra_headers: Vec::new(),
    };
    let commit_oid = repo.write_object(commit_obj).map_err(map_gix_err)?.detach();

    let ckpt_ref = format!("refs/ag/checkpoints/{session_id}/{seq:04}");
    repo.reference(
        ckpt_ref.as_str(),
        commit_oid,
        PreviousValue::Any,
        format!("ag checkpoint {session_id}/{seq:04}"),
    )
    .map_err(map_gix_err)?;

    let session_ref = format!("refs/ag/sessions/{session_id}");
    repo.reference(
        session_ref.as_str(),
        commit_oid,
        PreviousValue::Any,
        format!("ag session advance {session_id}"),
    )
    .map_err(map_gix_err)?;

    let admin_index = ctx
        .common_dir
        .join("worktrees")
        .join(session_id)
        .join("index");
    if admin_index.parent().is_some_and(Path::is_dir) {
        write_index_from_tree(&repo, new_tree_id, &admin_index)?;
    }

    Ok(SnapshotResult {
        commit_sha: commit_oid.to_string(),
        ref_name: ckpt_ref,
        files_changed,
        diff_bytes,
    })
}

/// Restores a session worktree, its index, and `refs/ag/sessions/<session_id>` to `target_commit`.
///
/// # Errors
/// Returns [`AgError::Git`] or [`AgError::Io`] if tree lookup or worktree restoration fails.
pub fn rollback_worktree_to_commit(
    ctx: &RepoContext,
    worktree_path: &Path,
    session_id: &str,
    target_commit: &str,
) -> AgResult<u32> {
    let repo = open_repo(&ctx.repo_root)?;
    let target_oid = parse_oid(target_commit)?;
    let target_tree_id = commit_tree_id(&repo, target_oid)?;
    let target_map = flatten_tree(&repo, target_tree_id)?;

    let restored = materialize_tree(&repo, worktree_path, &target_map, true)?;

    let session_ref = format!("refs/ag/sessions/{session_id}");
    repo.reference(
        session_ref.as_str(),
        target_oid,
        PreviousValue::Any,
        format!("ag rollback {session_id} -> {target_commit}"),
    )
    .map_err(map_gix_err)?;

    let admin_index = ctx
        .common_dir
        .join("worktrees")
        .join(session_id)
        .join("index");
    if admin_index.parent().is_some_and(Path::is_dir) {
        write_index_from_tree(&repo, target_tree_id, &admin_index)?;
    }

    Ok(restored)
}

/// Squashes and applies the verified session worktree onto `target_branch` as a clean regular Git commit.
///
/// When `auto_map_config` is `Some(cfg)` and `repo-map` is compiled + enabled (`auto_update_on_promote`),
/// deterministically regenerates `STRUCTURE.md` (and any split sub-files) into the promoted commit tree itself,
/// eliminating parallel-worktree merge conflicts on structure documentation.
///
/// Returns `(promoted_commit_sha, map_updated)`.
///
/// # Errors
/// Returns [`AgError::ConflictDetected`], [`AgError::Git`], or [`AgError::Io`].
#[allow(clippy::too_many_lines)]
pub fn promote_session_to_branch(
    ctx: &RepoContext,
    worktree_path: &Path,
    base_commit: &str,
    target_branch: &str,
    commit_message: &str,
    auto_map_config: Option<&Config>,
) -> AgResult<(String, bool)> {
    let repo = open_repo(&ctx.repo_root)?;
    let base_oid = parse_oid(base_commit)?;
    let target_ref_name = format!("refs/heads/{target_branch}");

    let mut target_ref = repo
        .try_find_reference(target_ref_name.as_str())
        .map_err(map_gix_err)?
        .ok_or_else(|| AgError::Git {
            message: format!("target branch `{target_branch}` does not exist"),
        })?;
    let target_tip_oid = target_ref
        .peel_to_id_in_place()
        .map_err(map_gix_err)?
        .detach();

    let session_map = snapshot_worktree_to_map(&repo, worktree_path)?;
    let target_tree_id = commit_tree_id(&repo, target_tip_oid)?;
    let target_map = flatten_tree(&repo, target_tree_id)?;

    #[cfg_attr(not(feature = "repo-map"), allow(unused_mut))]
    let mut final_map = if target_tip_oid == base_oid {
        session_map
    } else {
        let base_tree_id = commit_tree_id(&repo, base_oid)?;
        let base_map = flatten_tree(&repo, base_tree_id)?;
        merge_tree_maps(&base_map, &target_map, &session_map)?
    };

    #[cfg_attr(not(feature = "repo-map"), allow(unused_mut))]
    let mut map_updated = false;
    #[cfg(feature = "repo-map")]
    if let Some(cfg) = auto_map_config {
        if cfg.features.repo_map && cfg.repo_map.auto_update_on_promote {
            let mut blobs = Vec::with_capacity(final_map.len());
            let map_path = cfg.repo_map.output_path.replace('\\', "/");
            let mut existing_doc = None;

            for (path, (_, oid)) in &final_map {
                let blob = repo.find_blob(*oid).map_err(map_gix_err)?;
                if path == &map_path {
                    existing_doc = std::str::from_utf8(&blob.data).ok().map(ToOwned::to_owned);
                }
                blobs.push(FileBlobSnapshot {
                    path: path.clone(),
                    bytes: blob.data.clone(),
                });
            }

            let ignored_groups = scan_ignored_groups(&ctx.repo_root);
            let bundle = crate::map::build_map_bundle(
                target_branch,
                &target_tip_oid.to_string(),
                &blobs,
                ignored_groups,
                Vec::new(),
                existing_doc.as_deref(),
                cfg,
            );

            for (rel_path, content) in bundle.files {
                let blob_oid = repo
                    .write_blob(content.as_bytes())
                    .map_err(map_gix_err)?
                    .detach();
                let changed = final_map
                    .get(&rel_path)
                    .is_none_or(|(_, prev_oid)| *prev_oid != blob_oid);
                if changed {
                    map_updated = true;
                }
                final_map.insert(rel_path, (EntryKind::Blob.into(), blob_oid));
            }
        } else {
            tracing::trace!(feature = "repo_map", "skipped disabled hook");
        }
    }
    #[cfg(not(feature = "repo-map"))]
    let _ = auto_map_config;

    let final_tree_id = write_tree_from_map(&repo, &final_map)?;

    let sig = resolve_signature(&repo);
    let msg = if commit_message.ends_with('\n') {
        commit_message.to_string()
    } else {
        format!("{commit_message}\n")
    };
    let commit_obj = Commit {
        tree: final_tree_id,
        parents: std::iter::once(target_tip_oid).collect(),
        author: sig.clone(),
        committer: sig,
        encoding: None,
        message: BString::from(msg),
        extra_headers: Vec::new(),
    };
    let promoted_oid = repo.write_object(commit_obj).map_err(map_gix_err)?.detach();

    repo.reference(
        target_ref_name.as_str(),
        promoted_oid,
        PreviousValue::MustExistAndMatch(gix::refs::Target::Object(target_tip_oid)),
        format!("ag promote -> {target_branch}"),
    )
    .map_err(map_gix_err)?;

    // If the host repo HEAD is currently checked out to target_branch, sync changed paths & host index cleanly.
    let head_branch = repo
        .head()
        .ok()
        .and_then(|h| h.referent_name().map(|n| n.as_bstr().to_string()));
    if head_branch.as_deref() == Some(target_ref_name.as_str()) {
        apply_tree_delta_to_worktree(&repo, &ctx.repo_root, &target_map, &final_map)?;
        write_index_from_tree(&repo, final_tree_id, &ctx.git_dir.join("index"))?;
    }

    Ok((promoted_oid.to_string(), map_updated))
}

/// Performs an in-process 3-way merge of `peer_checkpoint_ref` into an active session's worktree.
///
/// Paths modified only by the peer are applied cleanly to the session worktree and index.
/// Paths modified differently by both the session and peer are left untouched and returned in `conflicts`.
///
/// Returns `(peer_commit_sha, merged_cleanly, files_updated, conflicts)`.
///
/// # Errors
/// Returns [`AgError::Git`] or [`AgError::Io`] on ref resolution, ODB read, or filesystem write failure.
pub fn sync_worktree_with_peer(
    ctx: &RepoContext,
    session_id: &str,
    worktree_path: &Path,
    base_commit: &str,
    peer_checkpoint_ref: &str,
) -> AgResult<(String, bool, u32, Vec<String>)> {
    let repo = open_repo(&ctx.repo_root)?;
    let base_oid = parse_oid(base_commit)?;
    let peer_sha = resolve_ref_to_commit(&ctx.repo_root, peer_checkpoint_ref)?;
    let peer_oid = parse_oid(&peer_sha)?;

    let base_tree_id = commit_tree_id(&repo, base_oid)?;
    let peer_tree_id = commit_tree_id(&repo, peer_oid)?;
    let base_map = flatten_tree(&repo, base_tree_id)?;
    let peer_map = flatten_tree(&repo, peer_tree_id)?;
    let session_map = snapshot_worktree_to_map(&repo, worktree_path)?;

    let mut all_paths = BTreeSet::new();
    all_paths.extend(base_map.keys().cloned());
    all_paths.extend(session_map.keys().cloned());
    all_paths.extend(peer_map.keys().cloned());

    let mut merged_map = TreeMap::new();
    let mut conflicts = Vec::new();
    let mut files_updated: u32 = 0;

    for path in all_paths {
        let b = base_map.get(&path);
        let s = session_map.get(&path);
        let p = peer_map.get(&path);

        if p == b || p == s {
            if let Some(val) = s {
                merged_map.insert(path, *val);
            }
        } else if s == b {
            if let Some(val) = p {
                merged_map.insert(path, *val);
            }
            files_updated = files_updated.saturating_add(1);
        } else {
            // Both session and peer modified this path differently — preserve session version and report conflict.
            if let Some(val) = s {
                merged_map.insert(path.clone(), *val);
            }
            conflicts.push(path);
        }
    }

    if files_updated > 0 {
        apply_tree_delta_to_worktree(&repo, worktree_path, &session_map, &merged_map)?;
        let merged_tree_id = write_tree_from_map(&repo, &merged_map)?;
        let admin_index = ctx
            .common_dir
            .join("worktrees")
            .join(session_id)
            .join("index");
        if admin_index.parent().is_some_and(Path::is_dir) {
            write_index_from_tree(&repo, merged_tree_id, &admin_index)?;
        }
    }

    let merged_cleanly = conflicts.is_empty();
    Ok((peer_sha, merged_cleanly, files_updated, conflicts))
}

/// Reads all blobs from a specific commit's tree into a POSIX-keyed map (pure in-memory `gix` read).
///
/// # Errors
/// Returns [`AgError::Git`] on commit/tree/blob lookup failure.
pub fn read_commit_tree_blobs(
    repo_root: &Path,
    commit_sha: &str,
) -> AgResult<BTreeMap<String, Vec<u8>>> {
    let repo = open_repo_fast(repo_root)?;
    let oid = parse_oid(commit_sha)?;
    let tree_id = commit_tree_id(&repo, oid)?;
    let map = flatten_tree(&repo, tree_id)?;
    let mut out = BTreeMap::new();
    for (path, (_, blob_oid)) in map {
        let blob = repo.find_blob(blob_oid).map_err(map_gix_err)?;
        out.insert(path, blob.data.clone());
    }
    Ok(out)
}

/// Reads all tracked files from `HEAD^{tree}` in-process via `gix` (falls back to worktree scan if unborn).
///
/// # Errors
/// Returns [`AgError::Git`] or [`AgError::Io`] on repository read failure.
pub fn read_head_or_worktree_blobs(repo_root: &Path) -> AgResult<Vec<FileBlobSnapshot>> {
    let repo = open_repo_fast(repo_root)?;
    if let Ok(head) = repo.head() {
        if let Ok(head_id) = head.into_peeled_id() {
            let tree_id = commit_tree_id(&repo, head_id.detach())?;
            let map = flatten_tree(&repo, tree_id)?;
            let mut out = Vec::with_capacity(map.len());
            for (path, (_, oid)) in map {
                let blob = repo.find_blob(oid).map_err(map_gix_err)?;
                out.push(FileBlobSnapshot {
                    path,
                    bytes: blob.data.clone(),
                });
            }
            return Ok(out);
        }
    }
    read_worktree_blobs(repo_root)
}

/// Reads all non-ignored files currently present in a working tree directory (POSIX `/` paths).
///
/// # Errors
/// Returns [`AgError::Io`] on filesystem failure.
pub fn read_worktree_blobs(worktree_root: &Path) -> AgResult<Vec<FileBlobSnapshot>> {
    let ignore_rules = load_ignore_rules(worktree_root);
    let mut out = Vec::new();
    collect_worktree_blobs_recursive(worktree_root, worktree_root, &ignore_rules, &mut out)?;
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

fn collect_worktree_blobs_recursive(
    root: &Path,
    dir: &Path,
    ignore_rules: &[IgnoreRule],
    out: &mut Vec<FileBlobSnapshot>,
) -> AgResult<()> {
    let entries = std::fs::read_dir(dir)
        .map_err(|err| AgError::io(format!("reading directory {}", dir.display()), err))?;

    for entry_res in entries {
        let entry = entry_res
            .map_err(|err| AgError::io(format!("iterating directory {}", dir.display()), err))?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str == ".git" || name_str == ".ag" {
            continue;
        }
        let path = entry.path();
        let rel = relative_posix_path(root, &path)?;
        let ft = entry
            .file_type()
            .map_err(|err| AgError::io(format!("stat {}", path.display()), err))?;
        let is_dir = ft.is_dir();
        if is_ignored(&rel, is_dir, ignore_rules) {
            continue;
        }
        if is_dir {
            collect_worktree_blobs_recursive(root, &path, ignore_rules, out)?;
        } else if ft.is_file() {
            let bytes = std::fs::read(&path)
                .map_err(|err| AgError::io(format!("reading {}", path.display()), err))?;
            out.push(FileBlobSnapshot { path: rel, bytes });
        }
    }
    Ok(())
}

/// Scans top-level & nested ignored files/directories and groups them deterministically with counts.
#[must_use]
pub fn scan_ignored_groups(repo_root: &Path) -> BTreeMap<String, usize> {
    let ignore_rules = load_ignore_rules(repo_root);
    let mut groups: BTreeMap<String, usize> = BTreeMap::new();
    scan_ignored_recursive(repo_root, repo_root, &ignore_rules, &mut groups, 0);
    groups
}

fn scan_ignored_recursive(
    root: &Path,
    dir: &Path,
    rules: &[IgnoreRule],
    groups: &mut BTreeMap<String, usize>,
    depth: usize,
) {
    if depth > 4 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str == ".git" {
            continue;
        }
        let path = entry.path();
        let Ok(rel) = relative_posix_path(root, &path) else {
            continue;
        };
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if name_str == ".ag" {
            *groups
                .entry(".ag/ (agent-git runtime)".to_string())
                .or_insert(0) += 1;
            continue;
        }
        if ft.is_dir() {
            if is_ignored(&rel, true, rules) {
                let key = format!("{rel}/");
                let count = std::fs::read_dir(&path).map_or(1, Iterator::count).max(1);
                *groups.entry(key).or_insert(0) += count;
            } else {
                scan_ignored_recursive(root, &path, rules, groups, depth + 1);
            }
        } else if ft.is_file() && is_ignored(&rel, false, rules) {
            let ext = path.extension().map_or_else(
                || "other".to_string(),
                |e| format!("*.{}", e.to_string_lossy()),
            );
            *groups.entry(ext).or_insert(0) += 1;
        }
    }
}

/// Computes an AST-first diff summary comparing a session worktree against `base_commit`.
///
/// When `use_ast` is `true` and `ast-leases` is compiled in, populates `changed_symbols` per modified Rust file;
/// otherwise gracefully downgrades to file-level status and byte delta statistics.
///
/// # Errors
/// Returns [`AgError::Git`] or [`AgError::Io`] on ODB or filesystem read failure.
pub fn diff_session_worktree(
    ctx: &RepoContext,
    session_id: &str,
    worktree_path: &Path,
    base_commit: &str,
    use_ast: bool,
) -> AgResult<DiffReport> {
    let repo = open_repo_fast(&ctx.repo_root)?;
    let base_oid = parse_oid(base_commit)?;
    let base_tree_id = commit_tree_id(&repo, base_oid)?;
    let base_map = flatten_tree(&repo, base_tree_id)?;
    let worktree_blobs = read_worktree_blobs(worktree_path)?;
    let wt_map: BTreeMap<String, Vec<u8>> = worktree_blobs
        .into_iter()
        .map(|b| (b.path, b.bytes))
        .collect();

    let ast_enabled = cfg!(feature = "ast-leases") && use_ast;
    let mut all_paths = BTreeSet::new();
    all_paths.extend(base_map.keys().cloned());
    all_paths.extend(wt_map.keys().cloned());

    let mut files = Vec::new();
    let mut total_diff_bytes: u64 = 0;

    for path in all_paths {
        match (base_map.get(&path), wt_map.get(&path)) {
            (None, Some(new_bytes)) => {
                let delta = u64::try_from(new_bytes.len()).unwrap_or(u64::MAX);
                total_diff_bytes = total_diff_bytes.saturating_add(delta);
                let changed_symbols = if ast_enabled {
                    std::str::from_utf8(new_bytes)
                        .map(|s| ast::changed_symbols_between(&path, "", s))
                        .unwrap_or_default()
                } else {
                    Vec::new()
                };
                files.push(DiffFileSummary {
                    path,
                    status: "added".to_string(),
                    diff_bytes: delta,
                    changed_symbols,
                });
            }
            (Some((_, old_oid)), None) => {
                let old_blob = repo.find_blob(*old_oid).map_err(map_gix_err)?;
                let delta = u64::try_from(old_blob.data.len()).unwrap_or(u64::MAX);
                total_diff_bytes = total_diff_bytes.saturating_add(delta);
                let changed_symbols = if ast_enabled {
                    std::str::from_utf8(&old_blob.data)
                        .map(|s| ast::changed_symbols_between(&path, s, ""))
                        .unwrap_or_default()
                } else {
                    Vec::new()
                };
                files.push(DiffFileSummary {
                    path,
                    status: "deleted".to_string(),
                    diff_bytes: delta,
                    changed_symbols,
                });
            }
            (Some((_, old_oid)), Some(new_bytes)) => {
                let old_blob = repo.find_blob(*old_oid).map_err(map_gix_err)?;
                if old_blob.data.as_slice() != new_bytes.as_slice() {
                    let delta = estimate_blob_diff_bytes(&old_blob.data, new_bytes);
                    total_diff_bytes = total_diff_bytes.saturating_add(delta);
                    let changed_symbols = if ast_enabled {
                        match (
                            std::str::from_utf8(&old_blob.data),
                            std::str::from_utf8(new_bytes),
                        ) {
                            (Ok(old_s), Ok(new_s)) => {
                                ast::changed_symbols_between(&path, old_s, new_s)
                            }
                            _ => Vec::new(),
                        }
                    } else {
                        Vec::new()
                    };
                    files.push(DiffFileSummary {
                        path,
                        status: "modified".to_string(),
                        diff_bytes: delta,
                        changed_symbols,
                    });
                }
            }
            (None, None) => {}
        }
    }

    let files_changed = u32::try_from(files.len()).unwrap_or(u32::MAX);
    Ok(DiffReport {
        session_id: session_id.to_string(),
        base_commit: base_commit.to_string(),
        files_changed,
        diff_bytes: total_diff_bytes,
        ast_enabled,
        files,
    })
}

fn open_repo(path: &Path) -> AgResult<gix::Repository> {
    gix::open(path).map_err(map_gix_err)
}

/// Opens a Git repository without loading global/system Git config files (sub-ms read-only ODB/ref hot path).
fn open_repo_fast(path: &Path) -> AgResult<gix::Repository> {
    gix::open_opts(path, gix::open::Options::isolated()).map_err(map_gix_err)
}

fn parse_oid(hex: &str) -> AgResult<ObjectId> {
    ObjectId::from_hex(hex.as_bytes()).map_err(|err| AgError::Git {
        message: format!("invalid object id `{hex}`: {err}"),
    })
}

fn commit_tree_id(repo: &gix::Repository, commit_oid: ObjectId) -> AgResult<ObjectId> {
    let commit = repo.find_commit(commit_oid).map_err(map_gix_err)?;
    Ok(commit.tree_id().map_err(map_gix_err)?.detach())
}

fn flatten_tree(repo: &gix::Repository, tree_id: ObjectId) -> AgResult<TreeMap> {
    let mut out = TreeMap::new();
    flatten_tree_recursive(repo, tree_id, "", &mut out)?;
    Ok(out)
}

fn flatten_tree_recursive(
    repo: &gix::Repository,
    tree_id: ObjectId,
    prefix: &str,
    out: &mut TreeMap,
) -> AgResult<()> {
    let tree = repo.find_tree(tree_id).map_err(map_gix_err)?;
    for entry_res in tree.iter() {
        let entry = entry_res.map_err(map_gix_err)?;
        let name = String::from_utf8_lossy(entry.filename()).to_string();
        let rel = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        let mode = entry.mode();
        let oid = entry.id().detach();
        if mode.is_tree() {
            flatten_tree_recursive(repo, oid, &rel, out)?;
        } else {
            out.insert(rel, (mode, oid));
        }
    }
    Ok(())
}

/// Builds a hierarchical set of sorted Git trees in ODB from a flat path map.
fn write_tree_from_map(repo: &gix::Repository, files: &TreeMap) -> AgResult<ObjectId> {
    enum Node {
        Leaf(EntryMode, ObjectId),
        Dir(BTreeMap<String, Node>),
    }

    fn insert(root: &mut BTreeMap<String, Node>, parts: &[&str], mode: EntryMode, oid: ObjectId) {
        if let Some((first, rest)) = parts.split_first() {
            if rest.is_empty() {
                root.insert((*first).to_string(), Node::Leaf(mode, oid));
            } else {
                let entry = root
                    .entry((*first).to_string())
                    .or_insert_with(|| Node::Dir(BTreeMap::new()));
                if let Node::Dir(children) = entry {
                    insert(children, rest, mode, oid);
                }
            }
        }
    }

    fn write_dir(repo: &gix::Repository, dir: &BTreeMap<String, Node>) -> AgResult<ObjectId> {
        let mut entries = Vec::with_capacity(dir.len());
        for (name, node) in dir {
            match node {
                Node::Leaf(mode, oid) => entries.push(Entry {
                    mode: *mode,
                    filename: BString::from(name.as_str()),
                    oid: *oid,
                }),
                Node::Dir(children) => {
                    let sub_oid = write_dir(repo, children)?;
                    entries.push(Entry {
                        mode: EntryKind::Tree.into(),
                        filename: BString::from(name.as_str()),
                        oid: sub_oid,
                    });
                }
            }
        }
        // `Entry::Ord` implements Git's canonical tree ordering (directories sorted with virtual '/').
        entries.sort();
        let tree_oid = repo
            .write_object(Tree { entries })
            .map_err(map_gix_err)?
            .detach();
        Ok(tree_oid)
    }

    let mut root: BTreeMap<String, Node> = BTreeMap::new();
    for (path, (mode, oid)) in files {
        let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
        insert(&mut root, &parts, *mode, *oid);
    }

    write_dir(repo, &root)
}

/// Walks a worktree directory, hashes non-ignored regular files into ODB, and returns a flat [`TreeMap`].
fn snapshot_worktree_to_map(repo: &gix::Repository, worktree_root: &Path) -> AgResult<TreeMap> {
    let ignore_rules = load_ignore_rules(worktree_root);
    let mut map = TreeMap::new();
    walk_worktree_recursive(repo, worktree_root, worktree_root, &ignore_rules, &mut map)?;
    Ok(map)
}

fn walk_worktree_recursive(
    repo: &gix::Repository,
    root: &Path,
    dir: &Path,
    ignore_rules: &[IgnoreRule],
    out: &mut TreeMap,
) -> AgResult<()> {
    let entries = std::fs::read_dir(dir)
        .map_err(|err| AgError::io(format!("reading directory {}", dir.display()), err))?;

    for entry_res in entries {
        let entry = entry_res
            .map_err(|err| AgError::io(format!("iterating directory {}", dir.display()), err))?;
        let file_name = entry.file_name();
        let name_str = file_name.to_string_lossy();
        if name_str == ".git" || name_str == ".ag" {
            continue;
        }

        let path = entry.path();
        let rel = relative_posix_path(root, &path)?;
        let file_type = entry
            .file_type()
            .map_err(|err| AgError::io(format!("stat {}", path.display()), err))?;
        let is_dir = file_type.is_dir();

        if is_ignored(&rel, is_dir, ignore_rules) {
            continue;
        }

        if is_dir {
            walk_worktree_recursive(repo, root, &path, ignore_rules, out)?;
        } else if file_type.is_file() {
            let bytes = std::fs::read(&path)
                .map_err(|err| AgError::io(format!("reading {}", path.display()), err))?;
            let blob_oid = repo.write_blob(&bytes).map_err(map_gix_err)?.detach();
            let mode = file_entry_mode(&path);
            out.insert(rel, (mode, blob_oid));
        }
    }
    Ok(())
}

fn materialize_tree(
    repo: &gix::Repository,
    worktree_root: &Path,
    target_map: &TreeMap,
    prune_extra: bool,
) -> AgResult<u32> {
    let mut restored_count: u32 = 0;

    if prune_extra {
        let ignore_rules = load_ignore_rules(worktree_root);
        prune_unlisted_files(worktree_root, worktree_root, target_map, &ignore_rules)?;
    }

    for (rel, (mode, oid)) in target_map {
        let dest = worktree_root.join(rel);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|err| AgError::io(format!("creating {}", parent.display()), err))?;
        }

        let blob = repo.find_blob(*oid).map_err(map_gix_err)?;
        let needs_write = match std::fs::read(&dest) {
            Ok(existing) => existing != blob.data,
            Err(_) => true,
        };
        if needs_write {
            std::fs::write(&dest, &blob.data)
                .map_err(|err| AgError::io(format!("writing {}", dest.display()), err))?;
            set_executable_if_needed(&dest, *mode);
            restored_count = restored_count.saturating_add(1);
        }
    }

    Ok(restored_count)
}

fn prune_unlisted_files(
    root: &Path,
    dir: &Path,
    target_map: &TreeMap,
    ignore_rules: &[IgnoreRule],
) -> AgResult<()> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Ok(());
    };

    for entry_res in entries {
        let entry =
            entry_res.map_err(|err| AgError::io(format!("iterating {}", dir.display()), err))?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str == ".git" || name_str == ".ag" {
            continue;
        }
        let path = entry.path();
        let rel = relative_posix_path(root, &path)?;
        let file_type = entry
            .file_type()
            .map_err(|err| AgError::io(format!("stat {}", path.display()), err))?;

        if file_type.is_dir() {
            if is_ignored(&rel, true, ignore_rules) {
                continue;
            }
            prune_unlisted_files(root, &path, target_map, ignore_rules)?;
            // Remove directory if empty after pruning
            if std::fs::read_dir(&path).is_ok_and(|mut it| it.next().is_none()) {
                let _ = std::fs::remove_dir(&path);
            }
        } else if !target_map.contains_key(&rel) && !is_ignored(&rel, false, ignore_rules) {
            std::fs::remove_file(&path)
                .map_err(|err| AgError::io(format!("removing {}", path.display()), err))?;
        }
    }
    Ok(())
}

fn apply_tree_delta_to_worktree(
    repo: &gix::Repository,
    worktree_root: &Path,
    old_map: &TreeMap,
    new_map: &TreeMap,
) -> AgResult<()> {
    // Delete files removed by promotion
    for old_path in old_map.keys() {
        if !new_map.contains_key(old_path) {
            let full = worktree_root.join(old_path);
            if full.is_file() {
                std::fs::remove_file(&full)
                    .map_err(|err| AgError::io(format!("removing {}", full.display()), err))?;
            }
        }
    }

    // Write added or modified files
    for (path, (mode, oid)) in new_map {
        let unchanged = old_map
            .get(path)
            .is_some_and(|(old_mode, old_oid)| old_mode == mode && old_oid == oid);
        if unchanged {
            continue;
        }
        let full = worktree_root.join(path);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|err| AgError::io(format!("creating {}", parent.display()), err))?;
        }
        let blob = repo.find_blob(*oid).map_err(map_gix_err)?;
        std::fs::write(&full, &blob.data)
            .map_err(|err| AgError::io(format!("writing {}", full.display()), err))?;
        set_executable_if_needed(&full, *mode);
    }

    Ok(())
}

fn merge_tree_maps(base: &TreeMap, target: &TreeMap, session: &TreeMap) -> AgResult<TreeMap> {
    let mut all_paths = BTreeSet::new();
    all_paths.extend(base.keys().cloned());
    all_paths.extend(target.keys().cloned());
    all_paths.extend(session.keys().cloned());

    let mut merged = TreeMap::new();
    let mut conflicts = Vec::new();

    for path in all_paths {
        let b = base.get(&path);
        let t = target.get(&path);
        let s = session.get(&path);

        if s == b {
            // Session didn't touch this path; keep target's version.
            if let Some(val) = t {
                merged.insert(path, *val);
            }
        } else if t == b || t == s {
            // Target didn't touch this path (or made identical change); apply session's version.
            if let Some(val) = s {
                merged.insert(path, *val);
            }
        } else {
            conflicts.push(path);
        }
    }

    if !conflicts.is_empty() {
        return Err(AgError::ConflictDetected {
            message: format!(
                "target branch modified overlapping path(s): {}",
                conflicts.join(", ")
            ),
        });
    }

    Ok(merged)
}

fn compute_tree_diff_stats(
    repo: &gix::Repository,
    old_map: &TreeMap,
    new_map: &TreeMap,
) -> AgResult<(u32, u64)> {
    let mut files_changed: u32 = 0;
    let mut diff_bytes: u64 = 0;

    let mut all_paths = BTreeSet::new();
    all_paths.extend(old_map.keys());
    all_paths.extend(new_map.keys());

    for path in all_paths {
        match (old_map.get(path), new_map.get(path)) {
            (None, Some((_, new_oid))) => {
                files_changed = files_changed.saturating_add(1);
                let size = repo.find_header(*new_oid).map_err(map_gix_err)?.size();
                diff_bytes = diff_bytes.saturating_add(size);
            }
            (Some((_, old_oid)), None) => {
                files_changed = files_changed.saturating_add(1);
                let size = repo.find_header(*old_oid).map_err(map_gix_err)?.size();
                diff_bytes = diff_bytes.saturating_add(size);
            }
            (Some((old_mode, old_oid)), Some((new_mode, new_oid))) => {
                if old_oid != new_oid || old_mode != new_mode {
                    files_changed = files_changed.saturating_add(1);
                    let old_blob = repo.find_blob(*old_oid).map_err(map_gix_err)?;
                    let new_blob = repo.find_blob(*new_oid).map_err(map_gix_err)?;
                    let delta = estimate_blob_diff_bytes(&old_blob.data, &new_blob.data);
                    diff_bytes = diff_bytes.saturating_add(delta);
                }
            }
            (None, None) => {}
        }
    }

    Ok((files_changed, diff_bytes))
}

fn estimate_blob_diff_bytes(old: &[u8], new: &[u8]) -> u64 {
    let old_lines: Vec<&[u8]> = old.split(|&b| b == b'\n').collect();
    let new_lines: Vec<&[u8]> = new.split(|&b| b == b'\n').collect();
    let common_prefix = old_lines
        .iter()
        .zip(new_lines.iter())
        .take_while(|(a, b)| a == b)
        .count();
    let old_rem = &old_lines[common_prefix..];
    let new_rem = &new_lines[common_prefix..];
    let common_suffix = old_rem
        .iter()
        .rev()
        .zip(new_rem.iter().rev())
        .take_while(|(a, b)| a == b)
        .count();

    let old_changed = &old_rem[..old_rem.len().saturating_sub(common_suffix)];
    let new_changed = &new_rem[..new_rem.len().saturating_sub(common_suffix)];

    let bytes: usize = old_changed
        .iter()
        .chain(new_changed.iter())
        .map(|l| l.len().saturating_add(1))
        .sum();
    u64::try_from(bytes).unwrap_or(u64::MAX)
}

fn write_index_from_tree(
    repo: &gix::Repository,
    tree_id: ObjectId,
    index_path: &Path,
) -> AgResult<()> {
    let state = gix::index::State::from_tree(
        &tree_id,
        &repo.objects,
        gix::validate::path::component::Options::default(),
    )
    .map_err(map_gix_err)?;
    let mut index_file = gix::index::File::from_state(state, index_path.to_path_buf());
    index_file
        .write(gix::index::write::Options::default())
        .map_err(map_gix_err)?;
    Ok(())
}

fn resolve_signature(repo: &gix::Repository) -> gix::actor::Signature {
    if let Some(Ok(sig_ref)) = repo.author() {
        return sig_ref.to_owned();
    }
    gix::actor::Signature {
        name: BString::from("agent-git"),
        email: BString::from("agent-git@local"),
        time: gix::date::Time::now_local_or_utc(),
    }
}

fn relative_posix_path(root: &Path, path: &Path) -> AgResult<String> {
    let rel = path.strip_prefix(root).map_err(|err| AgError::Internal {
        message: format!("path strip error: {err}"),
    })?;
    Ok(to_git_path(rel))
}

fn to_git_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

#[cfg(unix)]
fn file_entry_mode(path: &Path) -> EntryMode {
    use std::os::unix::fs::PermissionsExt;
    if std::fs::metadata(path)
        .map(|m| (m.permissions().mode() & 0o111) != 0)
        .unwrap_or(false)
    {
        EntryKind::BlobExecutable.into()
    } else {
        EntryKind::Blob.into()
    }
}

#[cfg(not(unix))]
fn file_entry_mode(_path: &Path) -> EntryMode {
    EntryKind::Blob.into()
}

#[cfg(unix)]
fn set_executable_if_needed(path: &Path, mode: EntryMode) {
    use std::os::unix::fs::PermissionsExt;
    if mode.is_executable() {
        if let Ok(meta) = std::fs::metadata(path) {
            let mut perms = meta.permissions();
            perms.set_mode(perms.mode() | 0o111);
            let _ = std::fs::set_permissions(path, perms);
        }
    }
}

#[cfg(not(unix))]
fn set_executable_if_needed(_path: &Path, _mode: EntryMode) {}

#[derive(Debug, Clone)]
struct IgnoreRule {
    pattern: String,
    dir_only: bool,
    anchored: bool,
}

fn load_ignore_rules(worktree_root: &Path) -> Vec<IgnoreRule> {
    let mut rules = Vec::new();
    let gitignore = worktree_root.join(".gitignore");
    if let Ok(content) = std::fs::read_to_string(gitignore) {
        for raw in content.lines() {
            let trimmed = raw.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('!') {
                continue;
            }
            let dir_only = trimmed.ends_with('/');
            let anchored = trimmed.starts_with('/');
            let pattern = trimmed
                .trim_start_matches('/')
                .trim_end_matches('/')
                .to_string();
            if !pattern.is_empty() {
                rules.push(IgnoreRule {
                    pattern,
                    dir_only,
                    anchored,
                });
            }
        }
    }
    rules
}

fn is_ignored(rel: &str, is_dir: bool, rules: &[IgnoreRule]) -> bool {
    for rule in rules {
        if rule.dir_only && !is_dir {
            continue;
        }
        if rule.anchored || rule.pattern.contains('/') {
            if glob_match(&rule.pattern, rel) {
                return true;
            }
        } else {
            let basename = rel.rsplit('/').next().unwrap_or(rel);
            if glob_match(&rule.pattern, basename) || glob_match(&rule.pattern, rel) {
                return true;
            }
        }
    }
    false
}

/// Simple deterministic `*` / `**` glob matcher for `.gitignore` patterns without pulling regex crates.
fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0, 0);
    let (mut star_p, mut star_t) = (None, 0);

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_p = Some(pi);
            star_t = ti;
            pi += 1;
        } else if let Some(sp) = star_p {
            pi = sp + 1;
            star_t += 1;
            ti = star_t;
        } else {
            return false;
        }
    }

    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }

    pi == p.len()
}

fn map_gix_err(err: impl std::fmt::Display) -> AgError {
    AgError::Git {
        message: err.to_string(),
    }
}
