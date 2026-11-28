//! @ag:role End-to-end Phase 0 CLI integration tests verifying init, doctor, stream purity, truncation, and exit codes.
//! @ag:gotcha Tests execute the real `ag` binary against isolated temporary Git repositories.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use ag_core::store::Store;
use serde_json::Value;
use std::process::Command;
use tempfile::TempDir;

fn ag_bin() -> &'static str {
    env!("CARGO_BIN_EXE_ag")
}

fn create_temp_git_repo() -> TempDir {
    let dir = TempDir::new().unwrap();
    let _ = gix::init(dir.path()).unwrap();
    dir
}

#[test]
fn init_and_doctor_config_json_have_zero_logs_on_stdout() {
    let repo = create_temp_git_repo();

    // 1. Run `ag init --format json`
    let init_out = Command::new(ag_bin())
        .args([
            "-C",
            repo.path().to_str().unwrap(),
            "init",
            "--format",
            "json",
        ])
        .output()
        .unwrap();
    assert_eq!(init_out.status.code(), Some(0));

    let init_json: Value = serde_json::from_slice(&init_out.stdout)
        .expect("ag init --format json must emit strictly valid JSON on stdout");
    assert_eq!(init_json["ok"], Value::Bool(true));
    assert_eq!(init_json["command"], Value::String("init".into()));
    assert_eq!(init_json["data"]["schema_version"], Value::from(1));
    assert!(repo.path().join(".ag/state.db").is_file());

    // 2. Run `ag doctor --config --format json -vvv --timing` with AG_LOG=trace
    let doc_out = Command::new(ag_bin())
        .env("AG_LOG", "trace")
        .args([
            "-C",
            repo.path().to_str().unwrap(),
            "doctor",
            "--config",
            "--format",
            "json",
            "-vvv",
            "--timing",
        ])
        .output()
        .unwrap();
    assert_eq!(doc_out.status.code(), Some(0));

    // stdout MUST still be pure, valid JSON despite `-vvv`, `--timing`, and `AG_LOG=trace`
    let doc_json: Value = serde_json::from_slice(&doc_out.stdout)
        .expect("ag doctor --config --format json must never mix logs into stdout");
    assert_eq!(doc_json["ok"], Value::Bool(true));
    assert_eq!(doc_json["data"]["healthy"], Value::Bool(true));
    assert!(doc_json["timing_ms"]["total"].is_f64());
    assert!(doc_json["data"]["config"].is_array());

    // stderr MUST contain tracing logs and timing line
    let stderr = String::from_utf8_lossy(&doc_out.stderr);
    assert!(stderr.contains("[timing]"));
}

#[test]
fn five_layer_config_precedence_through_cli() {
    let repo = create_temp_git_repo();

    // Initialize and write repo-level override
    let init_status = Command::new(ag_bin())
        .args(["-C", repo.path().to_str().unwrap(), "init"])
        .status()
        .unwrap();
    assert!(init_status.success());

    std::fs::write(
        repo.path().join(".ag/config.toml"),
        "[features]\ncomms = true\n[repo_map]\nverify_mode = \"strict\"\n",
    )
    .unwrap();

    // Env overrides repo; CLI overrides env
    let out = Command::new(ag_bin())
        .env("AG_FEATURES__COMMS", "true")
        .env("AG_LIMITS__SQLITE_CACHE_KB", "8192")
        .args([
            "-C",
            repo.path().to_str().unwrap(),
            "doctor",
            "--config",
            "--format",
            "json",
            "--no-comms",
            "--standalone",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));

    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    let entries = doc["data"]["config"].as_array().unwrap();

    let find = |key: &str| {
        entries
            .iter()
            .find(|e| e["key"].as_str() == Some(key))
            .unwrap()
    };

    assert_eq!(find("repo_map.verify_mode")["value"], "strict");
    assert_eq!(find("repo_map.verify_mode")["source"], "repo_file");

    assert_eq!(find("limits.sqlite_cache_kb")["value"], "8192");
    assert_eq!(find("limits.sqlite_cache_kb")["source"], "env");

    assert_eq!(find("features.comms")["value"], "false");
    assert_eq!(find("features.comms")["source"], "cli_flag");

    assert_eq!(find("mode.backend")["value"], "standalone");
    assert_eq!(find("mode.backend")["source"], "cli_flag");
}

#[test]
fn max_tokens_truncates_and_persists_full_output_blob() {
    let repo = create_temp_git_repo();

    let init_status = Command::new(ag_bin())
        .args(["-C", repo.path().to_str().unwrap(), "init"])
        .status()
        .unwrap();
    assert!(init_status.success());

    // Force tight token cap on verbose config output
    let out = Command::new(ag_bin())
        .args([
            "-C",
            repo.path().to_str().unwrap(),
            "doctor",
            "--config",
            "--format",
            "compact",
            "--max-tokens",
            "64",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));

    let parsed: Value = serde_json::from_slice(&out.stdout)
        .expect("truncated compact output must remain strictly valid JSON");
    assert_eq!(parsed["truncated"], Value::Bool(true));

    let ref_id = parsed["full_ref"]
        .as_str()
        .expect("truncated output inside initialized repo must include full_ref");
    assert!(ref_id.starts_with("out_"));

    // Verify full payload was persisted in SQLite `output_blobs`
    let store = Store::open(&repo.path().join(".ag/state.db"), 4096).unwrap();
    let full = store
        .get_output_blob_slice(ref_id, 0, None)
        .unwrap()
        .unwrap();
    let full_json: Value = serde_json::from_str(&full).unwrap();
    assert_eq!(full_json["command"], "doctor.config");
}

#[test]
fn deterministic_exit_codes_for_errors() {
    // Exit 3: Not a Git repository
    let non_git = TempDir::new().unwrap();
    let out = Command::new(ag_bin())
        .args([
            "-C",
            non_git.path().to_str().unwrap(),
            "init",
            "--format",
            "json",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3));
    let json: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["ok"], Value::Bool(false));
    assert_eq!(json["error"]["code"], "REPO_NOT_INITIALIZED");

    // Exit 2: Invalid AG_* environment variable
    let repo = create_temp_git_repo();
    let bad_env = Command::new(ag_bin())
        .env("AG_FEATURES__COMMS", "invalid_bool")
        .args([
            "-C",
            repo.path().to_str().unwrap(),
            "doctor",
            "--format",
            "json",
        ])
        .output()
        .unwrap();
    assert_eq!(bad_env.status.code(), Some(2));
    let json: Value = serde_json::from_slice(&bad_env.stdout).unwrap();
    assert_eq!(json["error"]["code"], "USAGE_ERROR");

    // Exit 2: Invalid CLI argument
    let bad_cli = Command::new(ag_bin())
        .args(["--definitely-not-a-valid-flag"])
        .output()
        .unwrap();
    assert_eq!(bad_cli.status.code(), Some(2));
}
