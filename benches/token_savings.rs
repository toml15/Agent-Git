//! @ag:role Reproducible Token-Savings Benchmark comparing Standard Git raw outputs vs `ag` compact/MCP outputs.
//! @ag:gotcha Asserts the >= 60% token reduction target and < 1,000-token MCP schema budget from `docs/EFFICIENCY.md`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use ag_core::backend::{CoordBackend, DirectBackend};
use ag_core::repo::{discover_repo, init_repo};
use ag_types::{
    BusPollRequest, BusPublishRequest, CheckpointCreateRequest, Config, DiffRequest,
    LeaseClaimRequest, MapOptions, SessionStartRequest, VerifyRunRequest,
};
use std::fmt::Write as _;
use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

struct StepMeasurement {
    name: &'static str,
    standard_bytes: usize,
    ag_bytes: usize,
}

impl StepMeasurement {
    const fn standard_tokens(&self) -> usize {
        self.standard_bytes.div_ceil(4)
    }

    const fn ag_tokens(&self) -> usize {
        self.ag_bytes.div_ceil(4)
    }

    #[allow(clippy::cast_precision_loss)]
    fn savings_pct(&self) -> f64 {
        if self.standard_bytes == 0 {
            return 0.0;
        }
        let saved = self.standard_bytes.saturating_sub(self.ag_bytes) as f64;
        (saved / self.standard_bytes as f64) * 100.0
    }
}

fn git_output(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(repo)
        .args(args)
        .output()
        .expect("git failed");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    let mut combined = String::from_utf8_lossy(&out.stdout).into_owned();
    combined.push_str(&String::from_utf8_lossy(&out.stderr));
    combined
}

fn build_synthetic_repo(root: &Path) {
    let _ = git_output(root, &["init", "-b", "main"]);
    let _ = git_output(root, &["config", "user.name", "Token Bench"]);
    let _ = git_output(root, &["config", "user.email", "bench@example.com"]);

    fs::create_dir_all(root.join("src/auth")).unwrap();
    fs::create_dir_all(root.join("src/billing")).unwrap();
    fs::create_dir_all(root.join("src/storage")).unwrap();
    fs::create_dir_all(root.join("tests")).unwrap();

    // Generate 24 realistic Rust source files with full implementations so standard
    // `git diff` and naive file scanning mirror real-world coding agent sessions.
    let areas = ["auth", "billing", "storage"];
    for (area_idx, area) in areas.iter().enumerate() {
        for i in 0..8 {
            let mut src = format!(
                "//! @ag:role {area} handler module {i} for request validation and state persistence.\n\
                 //! @ag:gotcha Preserve idempotency keys across retry boundaries.\n\n\
                 pub struct {area_cap}Handler{i} {{\n\
                     pub tenant_id: String,\n\
                     pub max_retries: u32,\n\
                     pub timeout_ms: u64,\n\
                 }}\n\n",
                area_cap = capitalize(area)
            );
            for fn_idx in 0..6 {
                let _ = writeln!(
                    src,
                    "/// Executes operation {fn_idx} for {area} module {i}.\n\
                     pub fn process_{area}_{i}_{fn_idx}(payload: &str, attempt: u32) -> Result<usize, String> {{\n\
                         if payload.is_empty() {{\n\
                             return Err(format!(\"empty payload in {area}_{i}_{fn_idx} on attempt {{attempt}}\"));\n\
                         }}\n\
                         let checksum = payload.bytes().fold({seed}usize, |acc, b| acc.wrapping_add(usize::from(b)));\n\
                         Ok(checksum.wrapping_add(attempt as usize))\n\
                     }}\n",
                    seed = area_idx * 100 + i * 10 + fn_idx
                );
            }
            fs::write(root.join(format!("src/{area}/mod_{i}.rs")), src).unwrap();
        }
    }

    fs::write(
        root.join("src/lib.rs"),
        "//! @ag:role Workspace root re-exporting auth, billing, and storage subsystems.\n\
         pub mod auth;\npub mod billing;\npub mod storage;\n",
    )
    .unwrap();

    let _ = git_output(root, &["add", "."]);
    let _ = git_output(root, &["commit", "-m", "feat: initial service modules"]);
}

fn capitalize(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

fn generate_verbose_verify_command() -> String {
    // Emits ~180 lines of realistic compiler/test noise + a failing test summary at the tail.
    // Works cross-platform via Rust's own test-friendly shell syntax.
    if cfg!(windows) {
        "powershell -NoProfile -Command \"1..160 | ForEach-Object { Write-Output ('   Compiling dep-crate-' + $_ + ' v0.1.' + $_ + ' (C:/workspace/target/debug/deps/libdep_' + $_ + '.rlib)') }; Write-Error 'test auth::mod_0::tests::rejects_expired_token ... FAILED (expected Err(Expired), got Ok(200))'; exit 1\"".to_string()
    } else {
        "sh -c 'i=1; while [ $i -le 160 ]; do echo \"   Compiling dep-crate-$i v0.1.$i (/workspace/target/debug/deps/libdep_$i.rlib)\"; i=$((i+1)); done; echo \"test auth::mod_0::tests::rejects_expired_token ... FAILED (expected Err(Expired), got Ok(200))\" >&2; exit 1'".to_string()
    }
}

fn run_raw_verify(workdir: &Path, cmd: &str) -> String {
    #[cfg(windows)]
    let out = {
        use std::os::windows::process::CommandExt;
        Command::new("cmd")
            .current_dir(workdir)
            .raw_arg("/S")
            .raw_arg("/C")
            .raw_arg(format!("\"{cmd}\""))
            .output()
            .expect("raw verify failed")
    };
    #[cfg(not(windows))]
    let out = Command::new("sh")
        .current_dir(workdir)
        .args(["-c", cmd])
        .output()
        .expect("raw verify failed");

    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    text
}

#[allow(clippy::too_many_lines)]
fn main() {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path();
    build_synthetic_repo(root);

    let verify_cmd = generate_verbose_verify_command();

    let mut cfg = Config::default();
    cfg.features.comms = true;
    cfg.features.ast_leases = true;
    cfg.features.repo_map = true;
    cfg.verify.commands = vec![verify_cmd.clone()];
    cfg.limits.verify_log_tail_lines = 12;
    cfg.limits.max_output_bytes = 4096;
    init_repo(root, &cfg).expect("init_repo");

    let ctx = discover_repo(root).expect("discover_repo");
    let backend = DirectBackend::new(ctx, cfg.clone());

    let mut steps = Vec::new();

    // -------------------------------------------------------------------------
    // Step 1: Repository orientation
    // Standard workflow: `git ls-files` + `git log --stat -n 3` + reading top 35 lines
    // of each tracked Rust file to understand module responsibilities and public structs.
    // `ag` workflow: single deterministic `ag map --format compact` (zero LLM tokens).
    // -------------------------------------------------------------------------
    let mut std_orient = String::new();
    std_orient.push_str(&git_output(root, &["ls-files"]));
    std_orient.push_str(&git_output(root, &["log", "--stat", "-n", "3"]));
    for file in git_output(root, &["ls-files"]).lines() {
        if Path::new(file)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("rs"))
        {
            let content = fs::read_to_string(root.join(file)).unwrap_or_default();
            let snippet: String = content.lines().take(35).collect::<Vec<_>>().join("\n");
            let _ = writeln!(std_orient, "=== {file} ===\n{snippet}");
        }
    }

    let map_report = backend
        .repo_map(MapOptions {
            write: false,
            check: false,
            include_leases: true,
        })
        .expect("repo_map");
    let ag_orient = serde_json::to_string(&map_report.map).expect("serialize map");
    steps.push(StepMeasurement {
        name: "1. Repo Orientation (ls-files + headers vs ag map)",
        standard_bytes: std_orient.len(),
        ag_bytes: ag_orient.len(),
    });

    // -------------------------------------------------------------------------
    // Step 2: Session start + multi-file edits + AST diff summary
    // Standard workflow: full `git diff` across 4 edited source files.
    // `ag` workflow: `ag diff --summary` (AST-first changed symbols & file stats).
    // -------------------------------------------------------------------------
    let session = backend
        .session_start(SessionStartRequest {
            agent_id: "bench-agent".to_string(),
            intent: "tighten auth & billing validation".to_string(),
            model_name: Some("claude-sonnet".to_string()),
            base_ref: None,
        })
        .expect("session_start");
    let wt = Path::new(&session.session.worktree_path);

    let _ = backend
        .lease_claim(LeaseClaimRequest {
            session_id: session.session.id.clone(),
            files: vec![
                "src/auth/mod_0.rs".to_string(),
                "src/auth/mod_1.rs".to_string(),
                "src/billing/mod_0.rs".to_string(),
                "src/storage/mod_0.rs".to_string(),
            ],
            symbols: vec!["process_auth_0_0".to_string()],
            intent: "enforce strict payload bounds".to_string(),
            ttl_s: 300,
            strict: false,
        })
        .expect("lease_claim");

    for rel in [
        "src/auth/mod_0.rs",
        "src/auth/mod_1.rs",
        "src/billing/mod_0.rs",
        "src/storage/mod_0.rs",
    ] {
        let path = wt.join(rel);
        let original = fs::read_to_string(&path).unwrap();
        let updated = original.replace(
            "payload.is_empty()",
            "payload.is_empty() || payload.len() > 65_536",
        ) + "\n/// Added strict validation helper.\npub fn validate_bounds(len: usize) -> bool {\n    len > 0 && len <= 65_536\n}\n";
        fs::write(&path, updated).unwrap();
    }

    let std_diff = git_output(wt, &["diff"]);
    let ag_diff = backend
        .diff_session(DiffRequest {
            session_id: session.session.id.clone(),
            summary_only: true,
        })
        .expect("diff_session");
    let ag_diff_json = serde_json::to_string(&ag_diff).expect("serialize diff");
    steps.push(StepMeasurement {
        name: "2. Multi-File Diff (raw git diff vs AST diff --summary)",
        standard_bytes: std_diff.len(),
        ag_bytes: ag_diff_json.len(),
    });

    // -------------------------------------------------------------------------
    // Step 3: Verification failure log handling
    // Standard workflow: raw compiler + test failure output dumped to agent context.
    // `ag` workflow: `ag verify` persists full log in `output_blobs` and returns
    // compact tail + `full_ref`.
    // -------------------------------------------------------------------------
    let _ckpt = backend
        .checkpoint_create(CheckpointCreateRequest {
            session_id: session.session.id.clone(),
            intent_note: "add payload bounds checks".to_string(),
        })
        .expect("checkpoint_create");

    let std_verify = run_raw_verify(wt, &verify_cmd);
    let ag_verify = backend
        .verify_run(VerifyRunRequest {
            session_id: session.session.id.clone(),
            checkpoint_id: None,
            full_log: false,
        })
        .expect("verify_run");
    assert!(!ag_verify.passed, "expected synthetic verify failure");
    assert!(
        ag_verify.full_ref.is_some(),
        "expected full_ref blob pointer"
    );
    let ag_verify_json = serde_json::to_string(&ag_verify).expect("serialize verify");
    steps.push(StepMeasurement {
        name: "3. Failing Verify Output (raw logs vs tail + full_ref)",
        standard_bytes: std_verify.len(),
        ag_bytes: ag_verify_json.len(),
    });

    // -------------------------------------------------------------------------
    // Step 4: Status & Peer Handoff Coordination
    // Standard workflow: `git status` + `git branch -vv` + `git show --stat`
    // `ag` workflow: `bus_publish` + `bus_poll` compact payload
    // -------------------------------------------------------------------------
    let mut std_handoff = git_output(wt, &["status"]);
    std_handoff.push_str(&git_output(root, &["branch", "-vv"]));
    std_handoff.push_str(&git_output(wt, &["show", "--stat", "HEAD"]));

    let _ = backend
        .bus_publish(BusPublishRequest {
            session_id: session.session.id.clone(),
            topic: "ContractReady".to_string(),
            payload_json: "{\"files\":[\"src/auth/mod_0.rs\"],\"symbol\":\"validate_bounds\"}"
                .to_string(),
            checkpoint_ref: None,
        })
        .expect("bus_publish");
    let poll = backend
        .bus_poll(BusPollRequest {
            since_seq: 0,
            topics: vec!["ContractReady".to_string()],
            limit: 10,
        })
        .expect("bus_poll");
    let ag_handoff = serde_json::to_string(&poll).expect("serialize poll");
    steps.push(StepMeasurement {
        name: "4. Status & Handoff (git status/show vs ag bus poll)",
        standard_bytes: std_handoff.len(),
        ag_bytes: ag_handoff.len(),
    });

    // Aggregate totals & print reproducible markdown report.
    let total_std_bytes: usize = steps.iter().map(|s| s.standard_bytes).sum();
    let total_ag_bytes: usize = steps.iter().map(|s| s.ag_bytes).sum();
    let total = StepMeasurement {
        name: "TOTAL",
        standard_bytes: total_std_bytes,
        ag_bytes: total_ag_bytes,
    };

    let mcp_tools = ag_mcp::MCP_TOOL_NAMES.len();
    let (mcp_schema_bytes, mcp_schema_tokens) = ag_mcp::schema_token_metrics();

    println!("\n=== agent-git Reproducible Token-Savings Benchmark ===");
    println!(
        "| Workflow Step | Standard Git (bytes / ~tok) | `ag` Compact/MCP (bytes / ~tok) | Reduction |"
    );
    println!("| :--- | ---: | ---: | ---: |");
    for s in &steps {
        println!(
            "| {} | {} B / {} tok | {} B / {} tok | {:.1}% |",
            s.name,
            s.standard_bytes,
            s.standard_tokens(),
            s.ag_bytes,
            s.ag_tokens(),
            s.savings_pct()
        );
    }
    println!(
        "| **{}** | **{} B / {} tok** | **{} B / {} tok** | **{:.1}%** |",
        total.name,
        total.standard_bytes,
        total.standard_tokens(),
        total.ag_bytes,
        total.ag_tokens(),
        total.savings_pct()
    );
    println!(
        "\nMCP Schema Footprint: {mcp_tools} tools, {mcp_schema_bytes} bytes (~{mcp_schema_tokens} tokens, budget < 1,000 tokens)"
    );

    assert!(
        total.savings_pct() >= 60.0,
        "expected >= 60% token reduction, got {:.1}%",
        total.savings_pct()
    );
    assert_eq!(mcp_tools, 9, "expected exactly 9 MCP tools");
    assert!(
        mcp_schema_tokens < 1000,
        "expected MCP schema < 1000 tokens, got {mcp_schema_tokens}"
    );
}
