//! @ag:role Phase 3 end-to-end integration tests verifying daemon lifecycle, auto-detect fallback, live push, and background shadow-merge.
//! @ag:gotcha Always shuts down spawned daemons cleanly via RAII guard so background processes never leak on failure.

#![cfg(feature = "daemon")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::Value;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use tempfile::TempDir;

fn ag_bin() -> &'static str {
    env!("CARGO_BIN_EXE_ag")
}

struct DaemonCleanupGuard {
    repo_root: PathBuf,
}

impl Drop for DaemonCleanupGuard {
    fn drop(&mut self) {
        let _ = Command::new(ag_bin())
            .args(["-C", self.repo_root.to_str().unwrap(), "daemon", "stop"])
            .output();
    }
}

fn create_seeded_repo() -> TempDir {
    let dir = TempDir::new().unwrap();
    let root = dir.path();

    let run_git = |args: &[&str]| {
        let out = Command::new("git")
            .current_dir(root)
            .args(args)
            .output()
            .expect("git must be installed");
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

    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("src/auth.rs"),
        "//! @ag:role Auth module.\npub fn verify_jwt() -> bool { true }\n",
    )
    .unwrap();

    run_git(&["add", "."]);
    run_git(&["commit", "-m", "chore: initial commit"]);

    dir
}

fn ag_json_env(repo: &Path, args: &[&str], envs: &[(&str, &str)]) -> (i32, Value) {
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

#[cfg(feature = "daemon")]
#[test]
#[allow(clippy::too_many_lines)]
fn daemon_lifecycle_auto_detect_fallback_and_unavailable_exit_code() {
    let dir = create_seeded_repo();
    let root = dir.path();
    let _guard = DaemonCleanupGuard {
        repo_root: root.to_path_buf(),
    };

    assert_eq!(ag_json_env(root, &["init"], &[]).0, 0);

    // 1. Forced `--daemon` with no server running and auto_spawn_daemon=false MUST exit 7 (DAEMON_UNAVAILABLE)
    let (code, unavail) = ag_json_env(root, &["--daemon", "session", "list"], &[]);
    assert_eq!(code, 7, "expected DAEMON_UNAVAILABLE (7)");
    assert_eq!(unavail["error"]["code"], "DAEMON_UNAVAILABLE");

    // 2. Default `auto` mode without daemon uses `direct` backend seamlessly
    let (code, direct_list) = ag_json_env(root, &["session", "list"], &[]);
    assert_eq!(code, 0);
    assert_eq!(direct_list["backend"], "direct");

    // 3. Start daemon and check status
    let (code, start_json) = ag_json_env(root, &["daemon", "start"], &[]);
    assert_eq!(code, 0);
    assert_eq!(start_json["data"]["running"], true);
    assert!(start_json["data"]["pid"].as_u64().is_some());

    let (code, status_json) = ag_json_env(root, &["daemon", "status"], &[]);
    assert_eq!(code, 0);
    assert_eq!(status_json["data"]["running"], true);

    // 4. `auto` mode now transparently routes through `daemon` backend!
    let (code, daemon_list) = ag_json_env(root, &["session", "list"], &[]);
    assert_eq!(code, 0);
    assert_eq!(daemon_list["backend"], "daemon");

    // `--standalone` still forces `direct` even while daemon is running
    let (code, standalone_list) = ag_json_env(root, &["--standalone", "session", "list"], &[]);
    assert_eq!(code, 0);
    assert_eq!(standalone_list["backend"], "direct");

    // `ag doctor` reports live daemon responsiveness
    let (code, doc) = ag_json_env(root, &["doctor"], &[]);
    assert_eq!(code, 0);
    let checks = doc["data"]["checks"].as_array().unwrap();
    let daemon_chk = checks.iter().find(|c| c["name"] == "daemon").unwrap();
    assert!(daemon_chk["message"]
        .as_str()
        .unwrap()
        .contains("Daemon responsive"));

    // 5. Stop daemon -> `auto` mode seamlessly falls back to `direct`
    let (code, stop_json) = ag_json_env(root, &["daemon", "stop"], &[]);
    assert_eq!(code, 0);
    assert_eq!(stop_json["data"]["running"], false);

    let (code, fallback_list) = ag_json_env(root, &["session", "list"], &[]);
    assert_eq!(code, 0);
    assert_eq!(fallback_list["backend"], "direct");
}

#[cfg(feature = "daemon")]
#[test]
#[allow(clippy::too_many_lines)]
fn live_bus_follow_and_background_shadow_merge_conflict_detection() {
    let dir = create_seeded_repo();
    let root = dir.path();
    let _guard = DaemonCleanupGuard {
        repo_root: root.to_path_buf(),
    };

    assert_eq!(ag_json_env(root, &["init"], &[]).0, 0);

    // Enable comms, ast_leases, and shadow_merge in repo config before starting daemon
    std::fs::write(
        root.join(".ag/config.toml"),
        r"[features]
worktrees = true
checkpoints = true
verify_gate = true
leases = true
ast_leases = true
comms = true
shadow_merge = true
repo_map = true
metrics_collection = true
",
    )
    .unwrap();

    // Start daemon with shadow_merge + comms active
    let (code, start_json) = ag_json_env(root, &["daemon", "start"], &[]);
    assert_eq!(code, 0);
    assert_eq!(start_json["data"]["running"], true);

    // Create 2 sessions via daemon
    let (code, s1) = ag_json_env(
        root,
        &[
            "session",
            "start",
            "--agent",
            "a1",
            "--intent",
            "refactor jwt",
        ],
        &[],
    );
    assert_eq!(code, 0);
    assert_eq!(s1["backend"], "daemon");
    let s1_id = s1["data"]["session"]["id"].as_str().unwrap().to_string();
    let s1_wt = PathBuf::from(s1["data"]["session"]["worktree_path"].as_str().unwrap());

    let (code, s2) = ag_json_env(
        root,
        &[
            "session",
            "start",
            "--agent",
            "a2",
            "--intent",
            "harden jwt",
        ],
        &[],
    );
    assert_eq!(code, 0);
    let s2_id = s2["data"]["session"]["id"].as_str().unwrap().to_string();
    let s2_wt = PathBuf::from(s2["data"]["session"]["worktree_path"].as_str().unwrap());

    // Spawn live subscriber (`ag bus poll --follow --max-events 2 --format jsonl`)
    let mut sub = Command::new(ag_bin())
        .args([
            "-C",
            root.to_str().unwrap(),
            "bus",
            "poll",
            "--since",
            "0",
            "--follow",
            "--max-events",
            "2",
            "--format",
            "jsonl",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    // Brief pause so subscriber registers on daemon broadcast channel
    std::thread::sleep(Duration::from_millis(120));

    // Event 1: Publish ContractReady over daemon
    let (code, pub_ev) = ag_json_env(
        root,
        &[
            "bus",
            "publish",
            "--session",
            &s1_id,
            "--topic",
            "ContractReady",
            "--payload",
            "{\"api\":\"v2\"}",
        ],
        &[],
    );
    assert_eq!(code, 0);
    assert_eq!(pub_ev["backend"], "daemon");

    // Event 2: Overlapping lease claim triggers live LeaseCollision push alert
    assert_eq!(
        ag_json_env(
            root,
            &[
                "lease",
                "claim",
                "--session",
                &s1_id,
                "--file",
                "src/auth.rs",
                "--intent",
                "Edit verify_jwt",
            ],
            &[],
        )
        .0,
        0
    );
    assert_eq!(
        ag_json_env(
            root,
            &[
                "lease",
                "claim",
                "--session",
                &s2_id,
                "--file",
                "src/auth.rs",
                "--intent",
                "Also edit verify_jwt",
            ],
            &[],
        )
        .0,
        0
    );

    // Read the 2 live pushed JSONL lines from subscriber
    let sub_stdout = sub.stdout.take().unwrap();
    let reader = BufReader::new(sub_stdout);
    let lines: Vec<Value> = reader
        .lines()
        .map(|l| serde_json::from_str::<Value>(&l.unwrap()).unwrap())
        .collect();
    let sub_status = sub.wait().unwrap();
    assert!(sub_status.success());
    assert_eq!(lines.len(), 2);
    let topics: Vec<&str> = lines.iter().filter_map(|v| v["topic"].as_str()).collect();
    assert!(topics.contains(&"ContractReady"));
    assert!(topics.contains(&"LeaseCollision"));

    // Now test background shadow-merge on checkpoint creation across conflicting worktrees
    std::fs::write(
        s1_wt.join("src/auth.rs"),
        "//! @ag:role Auth module.\npub fn verify_jwt() -> bool { true && 1 == 1 }\n",
    )
    .unwrap();
    std::fs::write(
        s2_wt.join("src/auth.rs"),
        "//! @ag:role Auth module.\npub fn verify_jwt() -> bool { false }\n",
    )
    .unwrap();

    assert_eq!(
        ag_json_env(
            root,
            &["checkpoint", "create", &s1_id, "--intent", "s1 jwt change",],
            &[],
        )
        .0,
        0
    );
    assert_eq!(
        ag_json_env(
            root,
            &[
                "checkpoint",
                "create",
                &s2_id,
                "--intent",
                "s2 conflicting jwt change",
            ],
            &[],
        )
        .0,
        0
    );

    // Poll until background shadow-merge worker opens the conflict ticket & ConflictAlert event
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut found_ticket = false;
    while Instant::now() < deadline {
        let (_, tkts) = ag_json_env(root, &["ticket", "list"], &[]);
        if tkts["data"].as_array().is_some_and(|arr| !arr.is_empty()) {
            assert_eq!(tkts["data"][0]["file_path"], "src/auth.rs");
            found_ticket = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        found_ticket,
        "background shadow-merge worker must auto-open conflict_ticket on conflicting checkpoints"
    );

    let (_, alerts) = ag_json_env(
        root,
        &["bus", "poll", "--since", "0", "--topic", "ConflictAlert"],
        &[],
    );
    assert!(
        !alerts["data"]["events"].as_array().unwrap().is_empty(),
        "background shadow-merge must publish ConflictAlert event"
    );

    // Also verify manual standalone `ag check-conflicts` returns conflicting file + AST symbol
    let (code, check) = ag_json_env(root, &["--standalone", "check-conflicts"], &[]);
    assert_eq!(code, 0);
    assert_eq!(check["backend"], "direct");
    assert_eq!(check["data"]["conflicts"].as_array().unwrap().len(), 1);
    assert_eq!(check["data"]["conflicts"][0]["file_path"], "src/auth.rs");
    let syms = check["data"]["conflicts"][0]["symbols"].as_array().unwrap();
    assert!(syms.iter().any(|s| s.as_str() == Some("fn verify_jwt")));
}
