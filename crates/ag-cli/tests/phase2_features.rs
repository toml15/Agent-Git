//! @ag:role Phase 2 integration tests covering repo-map, concurrent leases, AST diff, pull-comms, tickets, stats, analyze, and trace export.
//! @ag:gotcha Executes real `ag` CLI processes (including concurrent OS processes) against isolated temporary Git repos.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use tempfile::TempDir;

fn ag_bin() -> &'static str {
    env!("CARGO_BIN_EXE_ag")
}

fn create_rust_git_repo() -> TempDir {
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
    std::fs::write(root.join(".gitignore"), "/target\n*.tmp\n").unwrap();
    std::fs::write(
        root.join("src/auth.rs"),
        "//! @ag:role Auth token parser and session verifier.\n//! @ag:gotcha Never log raw tokens.\npub struct AuthToken(pub String);\npub fn parse_token(raw: &str) -> AuthToken { AuthToken(raw.to_string()) }\n",
    )
    .unwrap();
    std::fs::write(root.join("README.md"), "# Demo Repo\n").unwrap();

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

#[test]
#[allow(clippy::too_many_lines)]
fn map_write_preserves_manual_block_detects_drift_and_updates_on_promote() {
    let dir = create_rust_git_repo();
    let root = dir.path();

    assert_eq!(ag_json_env(root, &["init"], &[]).0, 0);

    // 1. Generate STRUCTURE.md via `ag map --write`
    let (code, map_json) = ag_json_env(root, &["map", "--write"], &[]);
    assert_eq!(code, 0);
    assert_eq!(map_json["data"]["drift_detected"], false);
    assert_eq!(map_json["data"]["wrote_files"][0], "STRUCTURE.md");

    let doc = std::fs::read_to_string(root.join("STRUCTURE.md")).unwrap();
    assert!(doc.contains("src/auth.rs"));
    assert!(doc.contains("Auth token parser and session verifier."));
    assert!(doc.contains("Never log raw tokens."));
    assert!(doc.contains("<!-- ag:manual:start section=\"flows\" -->"));

    // 2. Customize manual flows block and re-run `ag map --write` -> must preserve verbatim
    let custom_doc = doc.replace(
        "Add domain-specific flows here. `ag map --write` and `ag promote` preserve this block verbatim.",
        "Custom Flow: Client -> parse_token -> AuthToken",
    );
    std::fs::write(root.join("STRUCTURE.md"), &custom_doc).unwrap();

    // `ag map --check` passes (only manual block changed, auto blocks match)
    let (code, check_ok) = ag_json_env(root, &["map", "--check"], &[]);
    assert_eq!(code, 0);
    assert_eq!(check_ok["data"]["drift_detected"], false);

    // 3. Introduce drift inside auto block -> `ag map --check` must exit 5 (VERIFY_FAILED)
    let drifted = custom_doc.replace("Auth token parser", "STALE DRIFTED ROLE");
    std::fs::write(root.join("STRUCTURE.md"), &drifted).unwrap();
    let (code, check_drift) = ag_json_env(root, &["map", "--check"], &[]);
    assert_eq!(code, 5);
    assert_eq!(check_drift["data"]["drift_detected"], true);

    // Re-sync and commit STRUCTURE.md so manual block is tracked in Git
    assert_eq!(ag_json_env(root, &["map", "--write"], &[]).0, 0);
    let synced = std::fs::read_to_string(root.join("STRUCTURE.md")).unwrap();
    assert!(synced.contains("Custom Flow: Client -> parse_token -> AuthToken"));
    assert!(Command::new("git")
        .current_dir(root)
        .args(["add", "STRUCTURE.md"])
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .current_dir(root)
        .args(["commit", "-m", "docs: add structure map"])
        .status()
        .unwrap()
        .success());

    // 4. Start a session, add a new annotated file, promote -> STRUCTURE.md auto-regenerates in the promoted commit!
    let (_, s_json) = ag_json_env(
        root,
        &[
            "session",
            "start",
            "--agent",
            "coder-map",
            "--intent",
            "Add billing module",
        ],
        &[],
    );
    let sid = s_json["data"]["session"]["id"].as_str().unwrap();
    let wt = PathBuf::from(s_json["data"]["session"]["worktree_path"].as_str().unwrap());

    std::fs::write(
        wt.join("src/billing.rs"),
        "//! @ag:role Invoice generator and ledger writer.\npub fn charge() -> u64 { 42 }\n",
    )
    .unwrap();

    let (code, prom) = ag_json_env(
        root,
        &[
            "promote",
            sid,
            "--message",
            "feat: add billing module",
            "--skip-verify",
        ],
        &[],
    );
    assert_eq!(code, 0);
    assert_eq!(prom["data"]["map_updated"], true);

    let after_promote = std::fs::read_to_string(root.join("STRUCTURE.md")).unwrap();
    assert!(after_promote.contains("src/billing.rs"));
    assert!(after_promote.contains("Invoice generator and ledger writer."));
    assert!(after_promote.contains("Custom Flow: Client -> parse_token -> AuthToken"));
}

#[test]
#[allow(clippy::too_many_lines)]
fn concurrent_cli_leases_overlap_deterministically_and_ast_diff_extracts_symbols() {
    let dir = create_rust_git_repo();
    let root = dir.path();

    assert_eq!(ag_json_env(root, &["init"], &[]).0, 0);

    let (_, s1) = ag_json_env(
        root,
        &[
            "session",
            "start",
            "--agent",
            "a1",
            "--intent",
            "refactor auth",
        ],
        &[],
    );
    let (_, s2) = ag_json_env(
        root,
        &[
            "session",
            "start",
            "--agent",
            "a2",
            "--intent",
            "add expiry",
        ],
        &[],
    );
    let s1_id = s1["data"]["session"]["id"].as_str().unwrap().to_string();
    let s2_id = s2["data"]["session"]["id"].as_str().unwrap().to_string();
    let s1_wt = PathBuf::from(s1["data"]["session"]["worktree_path"].as_str().unwrap());

    // Spawn two concurrent OS processes claiming the same file + symbol via SQLite WAL IMMEDIATE transactions
    let r1 = root.to_path_buf();
    let r2 = root.to_path_buf();
    let id1 = s1_id.clone();
    let id2 = s2_id.clone();

    let h1 = thread::spawn(move || {
        ag_json_env(
            &r1,
            &[
                "lease",
                "claim",
                "--session",
                &id1,
                "--file",
                "src\\auth.rs",
                "--symbol",
                "parse_token",
                "--intent",
                "Refactor parser",
            ],
            &[("AG_FEATURES__AST_LEASES", "true")],
        )
    });
    let h2 = thread::spawn(move || {
        ag_json_env(
            &r2,
            &[
                "lease",
                "claim",
                "--session",
                &id2,
                "--file",
                "src/auth.rs",
                "--symbol",
                "parse_token",
                "--intent",
                "Add JWT expiry",
            ],
            &[("AG_FEATURES__AST_LEASES", "true")],
        )
    });

    let (c1, j1) = h1.join().unwrap();
    let (c2, j2) = h2.join().unwrap();
    assert_eq!(c1, 0);
    assert_eq!(c2, 0);

    // Exactly one process ran second and MUST observe deterministic overlap metadata for the peer!
    let o1 = j1["data"]["overlaps"].as_array().unwrap().len();
    let o2 = j2["data"]["overlaps"].as_array().unwrap().len();
    assert_eq!(
        o1 + o2,
        1,
        "second concurrent process must detect peer overlap"
    );

    // Verify `ag map --format compact` overlays active leases (and normalizes paths to POSIX `/`)
    let (code, map_compact) = ag_json_env(root, &["map"], &[]);
    assert_eq!(code, 0);
    let active_leases = map_compact["data"]["map"]["active_leases"]
        .as_array()
        .unwrap();
    assert_eq!(active_leases.len(), 2);
    assert_eq!(active_leases[0]["file_path"], "src/auth.rs");

    // Verify `ag diff --summary` extracts changed AST symbols when ast_leases = true
    std::fs::write(
        s1_wt.join("src/auth.rs"),
        "//! @ag:role Auth token parser and session verifier.\npub struct AuthToken(pub String);\npub fn parse_token(raw: &str) -> AuthToken { AuthToken(raw.trim().to_string()) }\npub fn verify_expiry() -> bool { true }\n",
    )
    .unwrap();

    let (code, diff_json) = ag_json_env(
        root,
        &["diff", &s1_id, "--summary"],
        &[("AG_FEATURES__AST_LEASES", "true")],
    );
    assert_eq!(code, 0);
    assert_eq!(diff_json["data"]["ast_enabled"], true);
    let syms = diff_json["data"]["files"][0]["changed_symbols"]
        .as_array()
        .unwrap();
    let sym_strs: Vec<&str> = syms.iter().filter_map(Value::as_str).collect();
    assert!(sym_strs.contains(&"fn parse_token"));
    assert!(sym_strs.contains(&"fn verify_expiry"));

    // Release leases cleanly
    let (code, rel) = ag_json_env(root, &["lease", "release", "--session", &s1_id], &[]);
    assert_eq!(code, 0);
    assert_eq!(rel["data"]["released_count"], 1);
}

#[test]
#[allow(clippy::too_many_lines)]
fn comms_bus_tickets_stats_analyze_trace_out_and_feature_disabled_exit_codes() {
    let dir = create_rust_git_repo();
    let root = dir.path();

    assert_eq!(ag_json_env(root, &["init"], &[]).0, 0);

    // 1. Disabled features MUST return exit code 6 (`FEATURE_DISABLED`)
    let (code, comms_off) = ag_json_env(
        root,
        &[
            "bus",
            "publish",
            "--session",
            "ses_test",
            "--topic",
            "ContractReady",
            "--payload",
            "{\"ok\":true}",
        ],
        &[],
    );
    assert_eq!(code, 6, "comms defaults to false -> must exit 6");
    assert_eq!(comms_off["error"]["code"], "FEATURE_DISABLED");

    let (code, map_off) = ag_json_env(root, &["map"], &[("AG_FEATURES__REPO_MAP", "false")]);
    assert_eq!(code, 6, "repo_map disabled -> must exit 6");
    assert_eq!(map_off["error"]["code"], "FEATURE_DISABLED");

    // 2. Pull-based bus publish & poll when comms = true
    let comms_env = &[("AG_FEATURES__COMMS", "true")];
    let (code, ev1) = ag_json_env(
        root,
        &[
            "bus",
            "publish",
            "--session",
            "ses_a",
            "--topic",
            "ContractReady",
            "--payload",
            "{\"schema\":\"v1\"}",
        ],
        comms_env,
    );
    assert_eq!(code, 0);
    let seq1 = ev1["data"]["seq"].as_i64().unwrap();

    let (code, poll) = ag_json_env(
        root,
        &["bus", "poll", "--since", "0", "--topic", "ContractReady"],
        comms_env,
    );
    assert_eq!(code, 0);
    assert_eq!(poll["data"]["latest_seq"], seq1);
    assert_eq!(poll["data"]["events"].as_array().unwrap().len(), 1);

    // 3. Conflict ticket round-limit auto-escalation (max_rounds = 2)
    let (code, tkt) = ag_json_env(
        root,
        &[
            "ticket",
            "open",
            "--file",
            "src/auth.rs",
            "--session-a",
            "ses_a",
            "--session-b",
            "ses_b",
            "--message",
            "Overlapping edit on parse_token",
            "--max-rounds",
            "2",
        ],
        comms_env,
    );
    assert_eq!(code, 0);
    let tkt_id = tkt["data"]["id"].as_str().unwrap().to_string();
    assert_eq!(tkt["data"]["status"], "open");

    let (code, r1) = ag_json_env(
        root,
        &[
            "ticket",
            "reply",
            &tkt_id,
            "--session",
            "ses_b",
            "--message",
            "Can I keep signature unchanged?",
        ],
        comms_env,
    );
    assert_eq!(code, 0);
    assert_eq!(r1["data"]["status"], "open");
    assert_eq!(r1["data"]["rounds_used"], 1);

    let (code, r2) = ag_json_env(
        root,
        &[
            "ticket",
            "reply",
            &tkt_id,
            "--session",
            "ses_a",
            "--message",
            "Still conflicting on return type",
        ],
        comms_env,
    );
    assert_eq!(code, 0);
    assert_eq!(r2["data"]["rounds_used"], 2);
    assert_eq!(
        r2["data"]["status"], "escalated",
        "reaching max_rounds must auto-escalate ticket"
    );

    // 4. Stats, Analyze, and --trace-out Chrome Trace export
    let trace_path = root.join(".ag/traces/run.json");
    let (code, stats_json) = ag_json_env(
        root,
        &[
            "stats",
            "--since",
            "7d",
            "--trace-out",
            trace_path.to_str().unwrap(),
        ],
        &[],
    );
    assert_eq!(code, 0);
    assert!(stats_json["data"]["total_commands"].as_u64().unwrap() >= 4);

    let trace_raw = std::fs::read_to_string(&trace_path).unwrap();
    let trace_doc: Value = serde_json::from_str(&trace_raw).unwrap();
    assert!(trace_doc["traceEvents"].is_array());

    let (code, analyze_json) = ag_json_env(root, &["analyze"], &[]);
    assert_eq!(code, 0);
    assert_eq!(analyze_json["data"]["bus_events_count"], 1);
    assert_eq!(analyze_json["data"]["tickets_escalated"], 1);
}
