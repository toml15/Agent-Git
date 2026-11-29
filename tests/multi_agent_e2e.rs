//! @ag:role End-to-end multi-agent simulation exercising daemon IPC, MCP stdio server, `repo_map` leases, handoff sync, shadow-merge conflict alerts, rollback, verify, and conflict-free promote.
//! @ag:gotcha Always guard spawned daemons with an RAII Drop helper so failed assertions never leave orphan background processes.

#![cfg(all(
    feature = "daemon",
    feature = "mcp",
    feature = "comms",
    feature = "shadow-merge",
    feature = "repo-map",
    feature = "ast-leases"
))]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::{json, Value};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Output, Stdio};
use std::time::{Duration, Instant};
use tempfile::TempDir;

const AG_BIN: &str = env!("CARGO_BIN_EXE_ag");

struct DaemonGuard {
    repo: PathBuf,
}

impl Drop for DaemonGuard {
    fn drop(&mut self) {
        let _ = Command::new(AG_BIN)
            .args([
                "--repo",
                &self.repo.to_string_lossy(),
                "daemon",
                "stop",
                "--format",
                "json",
            ])
            .output();
    }
}

struct McpClient {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl McpClient {
    fn spawn(repo: &Path) -> Self {
        let mut child = Command::new(AG_BIN)
            .args(["--repo", &repo.to_string_lossy(), "mcp", "serve"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("failed to spawn `ag mcp serve`");
        let stdin = child.stdin.take().expect("mcp stdin");
        let stdout = BufReader::new(child.stdout.take().expect("mcp stdout"));
        Self {
            child,
            stdin,
            stdout,
            next_id: 1,
        }
    }

    fn request(&mut self, method: &str, params: &Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        });
        let line = serde_json::to_string(&payload).expect("serialize mcp req");
        writeln!(self.stdin, "{line}").expect("write mcp stdin");
        self.stdin.flush().expect("flush mcp stdin");

        let mut resp_line = String::new();
        let n = self
            .stdout
            .read_line(&mut resp_line)
            .expect("read mcp stdout");
        assert!(n > 0, "MCP server closed stdout unexpectedly on {method}");
        let parsed: Value = serde_json::from_str(resp_line.trim()).unwrap_or_else(|e| {
            panic!("MCP stdout emitted non-JSON line ({e}): {resp_line:?}");
        });
        assert_eq!(parsed["jsonrpc"], "2.0");
        assert_eq!(parsed["id"], id);
        parsed
    }

    fn notify(&mut self, method: &str, params: &Value) {
        let payload = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params
        });
        let line = serde_json::to_string(&payload).expect("serialize mcp notif");
        writeln!(self.stdin, "{line}").expect("write mcp notif");
        self.stdin.flush().expect("flush mcp notif");
    }

    fn call_tool(&mut self, name: &str, arguments: &Value) -> Value {
        let resp = self.request(
            "tools/call",
            &json!({ "name": name, "arguments": arguments }),
        );
        assert!(
            resp.get("error").is_none(),
            "MCP JSON-RPC error for tool {name}: {resp}"
        );
        let result = &resp["result"];
        assert_eq!(
            result["isError"],
            json!(false),
            "MCP tool {name} returned isError=true: {result}"
        );
        let text = result["content"][0]["text"]
            .as_str()
            .expect("tool content[0].text");
        serde_json::from_str(text).unwrap_or_else(|e| {
            panic!("tool {name} text is not valid JSON ({e}): {text}");
        })
    }
}

impl Drop for McpClient {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn git_cmd(repo: &Path, args: &[&str]) -> String {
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
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn ag_cmd(repo: &Path, args: &[&str]) -> Output {
    Command::new(AG_BIN)
        .arg("--repo")
        .arg(repo)
        .args(args)
        .output()
        .expect("failed to execute ag")
}

fn ag_json(repo: &Path, args: &[&str]) -> Value {
    let mut full = args.to_vec();
    full.extend(["--format", "json"]);
    let out = ag_cmd(repo, &full);
    assert!(
        out.status.success(),
        "ag {:?} failed (code {:?}):\nstdout: {}\nstderr: {}",
        full,
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "ag {:?} produced invalid JSON ({e}): {}",
            full,
            String::from_utf8_lossy(&out.stdout)
        );
    })
}

fn setup_e2e_repo() -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path();

    git_cmd(root, &["init", "-b", "main"]);
    git_cmd(root, &["config", "user.name", "E2E Tester"]);
    git_cmd(root, &["config", "user.email", "e2e@example.com"]);

    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("src/lib.rs"),
        "//! @ag:role Library entry point.\npub mod contract;\npub mod consumer;\npub mod shared;\n",
    )
    .unwrap();
    fs::write(
        root.join("src/contract.rs"),
        "//! @ag:role API contract shared between parallel agents.\npub fn contract_version() -> u32 { 1 }\n",
    )
    .unwrap();
    fs::write(
        root.join("src/consumer.rs"),
        "//! @ag:role Consumer module reading the shared contract.\npub fn consume() -> u32 { crate::contract::contract_version() }\n",
    )
    .unwrap();
    fs::write(
        root.join("src/shared.rs"),
        "//! @ag:role Shared configuration constants.\npub const MAX_BATCH: usize = 16;\n",
    )
    .unwrap();

    // Seed STRUCTURE.md with a manual section that MUST survive conflict-free promotion.
    fs::write(
        root.join("STRUCTURE.md"),
        "# Repository Structure\n\n\
         <!-- ag:auto:start -->\nplaceholder\n<!-- ag:auto:end -->\n\n\
         <!-- ag:manual:start section=\"flows\" -->\n\
         ## End-to-End Flows\n\
         - Contract updates flow from `src/contract.rs` to `src/consumer.rs`.\n\
         <!-- ag:manual:end -->\n",
    )
    .unwrap();

    git_cmd(root, &["add", "."]);
    git_cmd(
        root,
        &["commit", "-m", "chore: initial multi-agent workspace"],
    );

    let _ = ag_json(root, &["init"]);

    // Enable multi-agent features + fast cross-platform verify command.
    let verify_cmd = if cfg!(windows) {
        "cmd /C echo verify-ok"
    } else {
        "sh -c 'echo verify-ok'"
    };
    let config_toml = format!(
        "[mode]\n\
         backend = \"auto\"\n\
         daemon_idle_timeout_s = 120\n\n\
         [features]\n\
         worktrees = true\n\
         checkpoints = true\n\
         verify_gate = true\n\
         leases = true\n\
         ast_leases = true\n\
         comms = true\n\
         shadow_merge = true\n\
         repo_map = true\n\
         metrics_collection = true\n\n\
         [repo_map]\n\
         output_path = \"STRUCTURE.md\"\n\
         auto_update_on_promote = true\n\
         verify_mode = \"warn\"\n\
         require_annotations = false\n\n\
         [verify]\n\
         commands = [\"{verify_cmd}\"]\n\
         timeout_s = 30\n\
         fail_fast = true\n"
    );
    fs::write(root.join(".ag/config.toml"), config_toml).unwrap();

    // Generate clean baseline STRUCTURE.md and commit it.
    let _ = ag_json(root, &["map", "--write"]);
    git_cmd(root, &["add", "STRUCTURE.md"]);
    git_cmd(
        root,
        &["commit", "-m", "docs: generate initial STRUCTURE.md"],
    );

    dir
}

#[test]
#[allow(clippy::too_many_lines, clippy::similar_names)]
fn two_parallel_agents_full_lifecycle_over_daemon_and_mcp() {
    let dir = setup_e2e_repo();
    let root = dir.path();

    // 1. Start the optional coordination daemon (RAII-guarded cleanup).
    let _daemon_guard = DaemonGuard {
        repo: root.to_path_buf(),
    };
    let start_resp = ag_json(root, &["daemon", "start"]);
    assert_eq!(start_resp["data"]["running"], json!(true));

    // 2. Connect Agent A via live `ag mcp serve` over stdio.
    let mut mcp_a = McpClient::spawn(root);
    let init_resp = mcp_a.request("initialize", &json!({ "protocolVersion": "2024-11-05" }));
    assert_eq!(init_resp["result"]["serverInfo"]["name"], "agent-git");
    mcp_a.notify("notifications/initialized", &json!({}));

    // Verify lean MCP schema: exactly 9 tools and < 1,000 estimated tokens.
    let tools_resp = mcp_a.request("tools/list", &json!({}));
    let tools = tools_resp["result"]["tools"]
        .as_array()
        .expect("tools array");
    assert_eq!(tools.len(), 9, "MCP must expose strictly 9 tools");
    let schema_bytes = serde_json::to_string(&tools_resp["result"]).unwrap().len();
    assert!(
        schema_bytes / 4 < 1000,
        "MCP tool schema exceeded 1,000 token budget ({schema_bytes} bytes)"
    );

    // 3. Agent A loads repo_map, starts a session, and claims `src/contract.rs`.
    let repo_map_a = mcp_a.call_tool("repo_map", &json!({ "include_leases": true }));
    assert!(
        repo_map_a["files"]
            .as_array()
            .is_some_and(|arr| arr.len() >= 4),
        "expected tracked files in repo_map: {repo_map_a}"
    );

    let sess_a = mcp_a.call_tool(
        "session_start",
        &json!({
            "agent_id": "agent-a",
            "intent": "implement v2 contract"
        }),
    );
    let sess_a_id = sess_a["session_id"]
        .as_str()
        .expect("sess_a session_id")
        .to_string();
    let wt_a = PathBuf::from(sess_a["worktree_path"].as_str().expect("wt_a"));
    let port_a = sess_a["port_base"].as_u64().expect("port_a");

    let claim_a = mcp_a.call_tool(
        "workspace_claim",
        &json!({
            "session_id": sess_a_id,
            "files": ["src/contract.rs"],
            "symbols": ["contract_version"],
            "intent": "upgrade contract to v2"
        }),
    );
    assert_eq!(claim_a["overlaps"], json!([]));

    // 4. Agent B starts its own MCP stdio session, loads repo_map (observing Agent A's active lease),
    //    starts a second isolated session, and claims `src/consumer.rs`.
    let mut mcp_b = McpClient::spawn(root);
    let _ = mcp_b.request("initialize", &json!({}));
    mcp_b.notify("notifications/initialized", &json!({}));

    let repo_map_b = mcp_b.call_tool("repo_map", &json!({ "include_leases": true }));
    let active_leases = repo_map_b["active_leases"]
        .as_array()
        .expect("active_leases");
    assert!(
        active_leases
            .iter()
            .any(|l| l["file_path"] == "src/contract.rs" && l["session_id"] == sess_a_id),
        "Agent B repo_map must surface Agent A's active lease: {repo_map_b}"
    );

    let sess_b = mcp_b.call_tool(
        "session_start",
        &json!({
            "agent_id": "agent-b",
            "intent": "update consumer for v2 contract"
        }),
    );
    let sess_b_id = sess_b["session_id"]
        .as_str()
        .expect("sess_b session_id")
        .to_string();
    let wt_b = PathBuf::from(sess_b["worktree_path"].as_str().expect("wt_b"));
    let port_b = sess_b["port_base"].as_u64().expect("port_b");
    assert_ne!(
        port_a, port_b,
        "parallel sessions must get distinct port bases"
    );

    let _ = mcp_b.call_tool(
        "workspace_claim",
        &json!({
            "session_id": sess_b_id,
            "files": ["src/consumer.rs"],
            "intent": "consume v2 contract"
        }),
    );

    // 5. Agent A edits `src/contract.rs` (updating its @ag:role) and adds `src/v2_adapter.rs`,
    //    creates a checkpoint, and publishes `ContractReady`.
    fs::write(
        wt_a.join("src/contract.rs"),
        "//! @ag:role API contract v2 shared between parallel agents.\n\
         pub fn contract_version() -> u32 { 2 }\n\
         pub fn shared_contract_v2() -> &'static str { \"v2-ready\" }\n",
    )
    .unwrap();
    fs::write(
        wt_a.join("src/v2_adapter.rs"),
        "//! @ag:role Compatibility adapter for v2 contract consumers.\n\
         pub fn adapt() -> u32 { crate::contract::contract_version() }\n",
    )
    .unwrap();
    let ckpt_a1 = mcp_a.call_tool(
        "checkpoint_create",
        &json!({
            "session_id": sess_a_id,
            "intent_note": "add shared_contract_v2"
        }),
    );
    let ckpt_a1_ref = ckpt_a1["checkpoint_ref"]
        .as_str()
        .expect("ckpt_a1 checkpoint_ref")
        .to_string();

    let _ = mcp_a.call_tool(
        "bus_publish",
        &json!({
            "session_id": sess_a_id,
            "topic": "ContractReady",
            "payload": { "symbol": "shared_contract_v2" },
            "checkpoint_ref": ckpt_a1_ref
        }),
    );

    // 6. Agent B polls the bus for `ContractReady` and runs `workspace_sync` cleanly.
    let poll_b = mcp_b.call_tool(
        "bus_poll",
        &json!({
            "since_seq": 0,
            "topics": ["ContractReady"],
            "limit": 10
        }),
    );
    let events = poll_b["events"].as_array().expect("poll events");
    let handoff = events
        .iter()
        .find(|e| e["topic"] == "ContractReady")
        .expect("expected ContractReady event");
    let peer_ref = handoff["checkpoint_ref"]
        .as_str()
        .expect("handoff checkpoint_ref");

    let sync_b = mcp_b.call_tool(
        "workspace_sync",
        &json!({
            "session_id": sess_b_id,
            "peer_checkpoint_ref": peer_ref
        }),
    );
    assert_eq!(
        sync_b["merged_cleanly"],
        json!(true),
        "expected clean sync: {sync_b}"
    );
    assert_eq!(sync_b["conflicts"], json!([]));
    let synced_contract = fs::read_to_string(wt_b.join("src/contract.rs")).unwrap();
    assert!(
        synced_contract.contains("shared_contract_v2"),
        "Agent B worktree must contain synced contract changes"
    );

    // Save a clean pre-conflict checkpoint for Agent B so it can roll back later.
    fs::write(
        wt_b.join("src/consumer.rs"),
        "//! @ag:role Consumer module reading the shared contract.\n\
         pub fn consume() -> &'static str { crate::contract::shared_contract_v2() }\n",
    )
    .unwrap();
    let ckpt_b1 = mcp_b.call_tool(
        "checkpoint_create",
        &json!({
            "session_id": sess_b_id,
            "intent_note": "adopt shared_contract_v2 cleanly"
        }),
    );
    let ckpt_b1_seq = ckpt_b1["seq"].as_i64().expect("ckpt_b1 seq");

    // 7. Conflicting edits on `src/shared.rs` -> background shadow-merge opens ticket + ConflictAlert!
    fs::write(
        wt_a.join("src/shared.rs"),
        "//! @ag:role Shared configuration constants.\npub const MAX_BATCH: usize = 64;\n",
    )
    .unwrap();
    let _ = mcp_a.call_tool(
        "checkpoint_create",
        &json!({
            "session_id": sess_a_id,
            "intent_note": "raise MAX_BATCH to 64"
        }),
    );

    fs::write(
        wt_b.join("src/shared.rs"),
        "//! @ag:role Shared configuration constants.\npub const MAX_BATCH: usize = 128;\n",
    )
    .unwrap();
    let _ = mcp_b.call_tool(
        "checkpoint_create",
        &json!({
            "session_id": sess_b_id,
            "intent_note": "raise MAX_BATCH to 128"
        }),
    );

    // Wait briefly for the daemon's background shadow-merge worker to emit ConflictAlert & open ticket.
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut alert_seen = false;
    while Instant::now() < deadline {
        let alerts = mcp_b.call_tool(
            "bus_poll",
            &json!({
                "since_seq": 0,
                "topics": ["ConflictAlert"],
                "limit": 20
            }),
        );
        if alerts["events"]
            .as_array()
            .is_some_and(|arr| !arr.is_empty())
        {
            alert_seen = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        alert_seen,
        "expected daemon background shadow-merge worker to publish ConflictAlert"
    );

    let tickets = ag_json(root, &["ticket", "list"]);
    let open_tickets = tickets["data"].as_array().expect("tickets array");
    assert!(
        open_tickets
            .iter()
            .any(|t| t["file_path"] == "src/shared.rs" && t["status"] == "open"),
        "expected auto-opened conflict ticket on src/shared.rs: {tickets}"
    );

    // 8. Agent B rolls back cleanly to its pre-conflict checkpoint (seq 1).
    let seq_str = ckpt_b1_seq.to_string();
    let rb = ag_json(
        root,
        &["checkpoint", "rollback", &sess_b_id, "--seq", &seq_str],
    );
    assert_eq!(rb["ok"], json!(true));
    let restored_shared = fs::read_to_string(wt_b.join("src/shared.rs")).unwrap();
    assert!(
        restored_shared.contains("MAX_BATCH: usize = 16"),
        "Agent B rollback must restore src/shared.rs"
    );

    // Re-running check-conflicts after Agent B's rollback should report zero conflicts.
    let check_after_rb = ag_json(root, &["check-conflicts"]);
    assert_eq!(
        check_after_rb["data"]["conflicts"],
        json!([]),
        "conflicts should clear after Agent B rolls back: {check_after_rb}"
    );

    // 9. Agent A verifies and promotes via MCP -> conflict-free STRUCTURE.md regeneration!
    let verify_a = mcp_a.call_tool("verify_run", &json!({ "session_id": sess_a_id }));
    assert_eq!(verify_a["passed"], json!(true), "verify failed: {verify_a}");

    let promote_a = mcp_a.call_tool(
        "session_promote",
        &json!({
            "session_id": sess_a_id,
            "target_branch": "main",
            "commit_message": "feat: upgrade shared contract to v2"
        }),
    );
    assert_eq!(
        promote_a["map_updated"],
        json!(true),
        "promote must regenerate STRUCTURE.md conflict-free: {promote_a}"
    );

    // Verify manual section preserved verbatim, clean working tree, and zero map drift.
    let structure_md = fs::read_to_string(root.join("STRUCTURE.md")).unwrap();
    assert!(
        structure_md.contains("Contract updates flow from `src/contract.rs` to `src/consumer.rs`."),
        "manual flows section in STRUCTURE.md must be preserved verbatim"
    );
    assert!(
        structure_md.contains("src/v2_adapter.rs"),
        "auto-generated STRUCTURE.md must include newly promoted src/v2_adapter.rs"
    );
    assert!(
        structure_md.contains("Compatibility adapter for v2 contract consumers."),
        "auto-generated STRUCTURE.md must include @ag:role from src/v2_adapter.rs"
    );

    let main_contract = fs::read_to_string(root.join("src/contract.rs")).unwrap();
    assert!(main_contract.contains("shared_contract_v2"));

    let porcelain = git_cmd(root, &["status", "--porcelain"]);
    assert!(
        porcelain.trim().is_empty(),
        "working tree on main must be clean after promote, got:\n{porcelain}"
    );

    let map_check = ag_cmd(root, &["map", "--check", "--format", "json"]);
    assert!(
        map_check.status.success(),
        "`ag map --check` must pass with 0 drift after promote: {}",
        String::from_utf8_lossy(&map_check.stdout)
    );
}
