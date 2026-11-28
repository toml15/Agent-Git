//! @ag:role Phase 1 end-to-end lifecycle integration tests covering worktrees, checkpoints, verify, output, and promote.
//! @ag:gotcha Exercises the real `ag` CLI binary against isolated temporary Git repositories with real commits.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

fn ag_bin() -> &'static str {
    env!("CARGO_BIN_EXE_ag")
}

/// Initializes a temporary Git repository with an initial commit on branch `main`.
fn create_seeded_git_repo() -> TempDir {
    let dir = TempDir::new().unwrap();
    let root = dir.path();

    let run_git = |args: &[&str]| {
        let out = Command::new("git")
            .current_dir(root)
            .args(args)
            .output()
            .expect("git must be installed for test fixture setup");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };

    run_git(&["init", "-b", "main"]);
    run_git(&["config", "user.name", "Test User"]);
    run_git(&["config", "user.email", "test@example.com"]);

    std::fs::write(root.join("app.txt"), "status=ok\n").unwrap();
    std::fs::write(root.join("README.md"), "# Demo\n").unwrap();

    run_git(&["add", "."]);
    run_git(&["commit", "-m", "chore: initial commit"]);

    dir
}

fn ag_json(repo: &Path, args: &[&str]) -> (i32, Value) {
    ag_json_with_env(repo, args, &[])
}

fn ag_json_with_env(repo: &Path, args: &[&str], envs: &[(&str, &str)]) -> (i32, Value) {
    let mut cmd = Command::new(ag_bin());
    cmd.args(["-C", repo.to_str().unwrap()]);
    cmd.args(args);
    cmd.args(["--format", "json"]);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let out = cmd.output().unwrap();
    let code = out.status.code().unwrap_or(-1);
    let parsed: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "stdout was not valid JSON for `ag {:?}` (exit={code}): {e}\nstdout: {}\nstderr: {}",
            args,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    });
    (code, parsed)
}

#[cfg(windows)]
fn verify_check_command() -> &'static str {
    "findstr /C:\"status=ok\" app.txt"
}

#[cfg(not(windows))]
fn verify_check_command() -> &'static str {
    "grep -q 'status=ok' app.txt"
}

#[test]
#[allow(clippy::too_many_lines)]
fn full_phase1_lifecycle_init_session_checkpoint_verify_rollback_promote() {
    let repo_dir = create_seeded_git_repo();
    let root = repo_dir.path();

    // 1. ag init
    let (code, init_json) = ag_json(root, &["init"]);
    assert_eq!(code, 0);
    assert_eq!(init_json["ok"], true);

    // Configure verification command checking app.txt contains "status=ok"
    let cfg = format!(
        "[verify]\ncommands = [{}]\ntimeout_s = 30\nfail_fast = true\n",
        serde_json::to_string(verify_check_command()).unwrap()
    );
    std::fs::write(root.join(".ag/config.toml"), cfg).unwrap();

    // 2. ag session start
    let (code, start_json) = ag_json(
        root,
        &[
            "session",
            "start",
            "--agent",
            "coder-1",
            "--intent",
            "Update app behavior safely",
        ],
    );
    assert_eq!(code, 0);
    let session_id = start_json["data"]["session"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let worktree_path = PathBuf::from(
        start_json["data"]["session"]["worktree_path"]
            .as_str()
            .unwrap(),
    );
    assert_eq!(start_json["data"]["session"]["port_base"], 10000);
    assert_eq!(start_json["data"]["env"]["AG_PORT_BASE"], "10000");
    assert!(worktree_path.is_dir());
    assert_eq!(
        std::fs::read_to_string(worktree_path.join("app.txt")).unwrap(),
        "status=ok\n"
    );

    // Verify `git worktree list` recognizes our in-process linked worktree!
    let wt_list = Command::new("git")
        .current_dir(root)
        .args(["worktree", "list"])
        .output()
        .unwrap();
    assert!(wt_list.status.success());
    assert!(String::from_utf8_lossy(&wt_list.stdout).contains(&session_id));

    // 3. Edit worktree with a broken change + create checkpoint #1
    std::fs::write(worktree_path.join("app.txt"), "status=broken\n").unwrap();
    std::fs::write(
        worktree_path.join("temp_bad.txt"),
        "should disappear on rollback\n",
    )
    .unwrap();

    let (code, ckpt_json) = ag_json(
        root,
        &[
            "checkpoint",
            "create",
            &session_id,
            "--intent",
            "Broken experiment",
        ],
    );
    assert_eq!(code, 0);
    assert_eq!(ckpt_json["data"]["seq"], 1);
    assert_eq!(ckpt_json["data"]["files_changed"], 2);
    assert!(ckpt_json["data"]["diff_bytes"].as_u64().unwrap() > 0);

    // 4. ag verify (must FAIL with exit code 5 and return full_ref)
    let (code, verify_fail) = ag_json(root, &["verify", &session_id]);
    assert_eq!(code, 5, "failing verify must exit with VERIFY_FAILED (5)");
    assert_eq!(verify_fail["data"]["passed"], false);
    assert_eq!(
        verify_fail["data"]["failed_command"],
        verify_check_command()
    );
    let full_ref = verify_fail["full_ref"]
        .as_str()
        .expect("verify failure must persist full log and emit full_ref")
        .to_string();
    assert!(full_ref.starts_with("out_"));

    // 4b. Inspect full verification log via `ag output <ref_id>` with offset & limit
    let (code, out_slice) = ag_json(
        root,
        &["output", &full_ref, "--offset", "0", "--limit", "32"],
    );
    assert_eq!(code, 0);
    assert_eq!(out_slice["data"]["ref_id"], full_ref);
    assert!(out_slice["data"]["returned_bytes"].as_u64().unwrap() <= 32);
    assert!(out_slice["data"]["content"]
        .as_str()
        .unwrap()
        .contains("COMMAND"));

    // 4c. Attempting to promote while verification failed must be blocked (exit code 5)
    let (code, blocked_promote) = ag_json(
        root,
        &[
            "promote",
            &session_id,
            "--target",
            "main",
            "--message",
            "should fail gate",
        ],
    );
    assert_eq!(code, 5);
    assert_eq!(blocked_promote["error"]["code"], "VERIFY_FAILED");

    // 5. Rollback to base commit (`--to-base`) cleanly restoring app.txt and removing temp_bad.txt
    let (code, rb_json) = ag_json(root, &["checkpoint", "rollback", &session_id, "--to-base"]);
    assert_eq!(code, 0);
    assert_eq!(
        std::fs::read_to_string(worktree_path.join("app.txt")).unwrap(),
        "status=ok\n"
    );
    assert!(!worktree_path.join("temp_bad.txt").exists());
    assert!(rb_json["data"]["target_commit"].is_string());

    // 6. Apply a valid edit (keeping status=ok and adding a new feature file)
    std::fs::write(worktree_path.join("app.txt"), "status=ok\nfeature=v2\n").unwrap();
    std::fs::write(worktree_path.join("feature.txt"), "hello from session\n").unwrap();

    // 7. ag verify (must PASS with exit code 0)
    let (code, verify_pass) = ag_json(root, &["verify", &session_id]);
    assert_eq!(code, 0);
    assert_eq!(verify_pass["data"]["passed"], true);

    // 8. ag promote onto main
    let (code, promote_json) = ag_json(
        root,
        &[
            "promote",
            &session_id,
            "--target",
            "main",
            "--message",
            "feat: add feature v2",
        ],
    );
    assert_eq!(code, 0);
    assert_eq!(promote_json["data"]["target_branch"], "main");
    assert_eq!(promote_json["data"]["verify_status"], "passed");
    assert_eq!(promote_json["data"]["worktree_removed"], true);
    assert!(!worktree_path.exists());

    // Verify host repo reflects the promoted commit and has a clean git status
    assert_eq!(
        std::fs::read_to_string(root.join("app.txt")).unwrap(),
        "status=ok\nfeature=v2\n"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("feature.txt")).unwrap(),
        "hello from session\n"
    );

    let git_log = Command::new("git")
        .current_dir(root)
        .args(["log", "-1", "--pretty=%s"])
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&git_log.stdout).trim(),
        "feat: add feature v2"
    );

    let git_status = Command::new("git")
        .current_dir(root)
        .args(["status", "--porcelain"])
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&git_status.stdout).trim(),
        "",
        "host worktree and index must be clean after promote"
    );

    // Session list shows 0 active sessions and 1 promoted with --all
    let (code, active_list) = ag_json(root, &["session", "list"]);
    assert_eq!(code, 0);
    assert_eq!(active_list["data"].as_array().unwrap().len(), 0);

    let (code, all_list) = ag_json(root, &["session", "list", "--all"]);
    assert_eq!(code, 0);
    assert_eq!(all_list["data"].as_array().unwrap().len(), 1);
    assert_eq!(all_list["data"][0]["status"], "promoted");
}

#[test]
fn port_slots_worktree_limit_discard_and_feature_disabled_work_correctly() {
    let repo_dir = create_seeded_git_repo();
    let root = repo_dir.path();

    let (code, _) = ag_json(root, &["init"]);
    assert_eq!(code, 0);

    // Disabled worktrees feature must return exit code 6 (FEATURE_DISABLED)
    let (code, disabled) = ag_json_with_env(
        root,
        &[
            "session",
            "start",
            "--agent",
            "a1",
            "--intent",
            "blocked by toggle",
        ],
        &[("AG_FEATURES__WORKTREES", "false")],
    );
    assert_eq!(code, 6);
    assert_eq!(disabled["error"]["code"], "FEATURE_DISABLED");

    // Cap max_active_worktrees to 2
    let (code, s1) = ag_json_with_env(
        root,
        &["session", "start", "--agent", "a1", "--intent", "task 1"],
        &[("AG_LIMITS__MAX_ACTIVE_WORKTREES", "2")],
    );
    assert_eq!(code, 0);
    assert_eq!(s1["data"]["session"]["port_base"], 10000);
    let s1_id = s1["data"]["session"]["id"].as_str().unwrap().to_string();

    let (code, s2) = ag_json_with_env(
        root,
        &["session", "start", "--agent", "a2", "--intent", "task 2"],
        &[("AG_LIMITS__MAX_ACTIVE_WORKTREES", "2")],
    );
    assert_eq!(code, 0);
    assert_eq!(s2["data"]["session"]["port_base"], 10100);

    // 3rd active session rejected by max_active_worktrees
    let (code, s3) = ag_json_with_env(
        root,
        &["session", "start", "--agent", "a3", "--intent", "task 3"],
        &[("AG_LIMITS__MAX_ACTIVE_WORKTREES", "2")],
    );
    assert_eq!(code, 2);
    assert_eq!(s3["ok"], false);

    // Discard s1 -> frees port slot 10000 and removes worktree
    let (code, disc) = ag_json(root, &["session", "discard", &s1_id]);
    assert_eq!(code, 0);
    assert_eq!(disc["data"]["worktree_removed"], true);
    assert_eq!(disc["data"]["ref_deleted"], true);

    // Next session reuses slot 10000
    let (code, s4) = ag_json_with_env(
        root,
        &["session", "start", "--agent", "a4", "--intent", "task 4"],
        &[("AG_LIMITS__MAX_ACTIVE_WORKTREES", "2")],
    );
    assert_eq!(code, 0);
    assert_eq!(s4["data"]["session"]["port_base"], 10000);
}

#[test]
fn promote_detects_three_way_conflict_when_target_diverged_on_same_file() {
    let repo_dir = create_seeded_git_repo();
    let root = repo_dir.path();

    let (code, _) = ag_json(root, &["init"]);
    assert_eq!(code, 0);

    let (_, s1) = ag_json(
        root,
        &["session", "start", "--agent", "a1", "--intent", "edit 1"],
    );
    let (_, s2) = ag_json(
        root,
        &["session", "start", "--agent", "a2", "--intent", "edit 2"],
    );

    let s1_id = s1["data"]["session"]["id"].as_str().unwrap();
    let s1_wt = PathBuf::from(s1["data"]["session"]["worktree_path"].as_str().unwrap());
    let s2_id = s2["data"]["session"]["id"].as_str().unwrap();
    let s2_wt = PathBuf::from(s2["data"]["session"]["worktree_path"].as_str().unwrap());

    std::fs::write(s1_wt.join("app.txt"), "status=ok\nfrom=s1\n").unwrap();
    std::fs::write(s2_wt.join("app.txt"), "status=ok\nfrom=s2\n").unwrap();

    // Promote s1 cleanly (verify_gate disabled for brevity)
    let (code, _) = ag_json_with_env(
        root,
        &["promote", s1_id, "--message", "feat: s1"],
        &[("AG_FEATURES__VERIFY_GATE", "false")],
    );
    assert_eq!(code, 0);

    // Promoting s2 on overlapping app.txt must return exit code 4 (CONFLICT_DETECTED)
    let (code, conflict) = ag_json_with_env(
        root,
        &["promote", s2_id, "--message", "feat: s2"],
        &[("AG_FEATURES__VERIFY_GATE", "false")],
    );
    assert_eq!(code, 4);
    assert_eq!(conflict["error"]["code"], "CONFLICT_DETECTED");
}
