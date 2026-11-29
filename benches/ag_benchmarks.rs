//! @ag:role Criterion micro- and macro-benchmarks for cold-start discovery, checkpoints, repo maps, SQLite leases, and shadow-merge checks.
//! @ag:gotcha Benchmarks mutate temporary git repos on disk; keep setup outside `b.iter` so only the hot path is measured.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use ag_core::backend::{CoordBackend, DirectBackend};
use ag_core::repo::{discover_repo, init_repo};
use ag_types::{
    CheckpointCreateRequest, Config, LeaseClaimRequest, MapOptions, SessionStartRequest,
};
use criterion::{black_box, criterion_group, criterion_main, Criterion};
use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use tempfile::TempDir;

fn git_cmd(repo: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(repo)
        .args(args)
        .output()
        .expect("git invocation failed");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
}

fn setup_repo(num_files: usize) -> (TempDir, Config) {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path();

    git_cmd(root, &["init", "-b", "main"]);
    git_cmd(root, &["config", "user.name", "Bench Runner"]);
    git_cmd(root, &["config", "user.email", "bench@example.com"]);

    fs::create_dir_all(root.join("src/modules")).unwrap();
    fs::write(
        root.join("src/lib.rs"),
        "//! @ag:role Root library crate entry point.\npub mod modules;\n",
    )
    .unwrap();

    for i in 0..num_files {
        let content = format!(
            "//! @ag:role Synthetic module {i} for deterministic benchmark workload.\n\
             //! @ag:gotcha Keep invariants aligned across callers.\n\
             pub struct Service{i} {{ pub id: u64 }}\n\
             impl Service{i} {{\n\
                 pub fn execute(&self, input: u64) -> u64 {{ self.id.wrapping_add(input) }}\n\
             }}\n"
        );
        fs::write(root.join(format!("src/modules/mod_{i:03}.rs")), content).unwrap();
    }

    // Add realistic gitignored build artifacts so ag map ignored-file grouping is exercised.
    fs::write(root.join(".gitignore"), "target/\n*.log\n").unwrap();
    fs::create_dir_all(root.join("target/debug")).unwrap();
    for i in 0..12 {
        fs::write(root.join(format!("target/debug/artifact_{i}.rlib")), "bin").unwrap();
    }

    git_cmd(root, &["add", "."]);
    git_cmd(root, &["commit", "-m", "chore: seed benchmark repository"]);

    let mut cfg = Config::default();
    cfg.features.comms = true;
    cfg.features.shadow_merge = true;
    cfg.features.ast_leases = true;
    cfg.features.repo_map = true;
    init_repo(root, &cfg).expect("init_repo");

    (dir, cfg)
}

fn bench_repo_discover_and_session_list(c: &mut Criterion) {
    let (dir, cfg) = setup_repo(24);
    let root = dir.path().to_path_buf();

    // Seed one active session so session_list returns real rows.
    let ctx = discover_repo(&root).unwrap();
    let backend = DirectBackend::new(ctx, cfg.clone());
    let _ = backend
        .session_start(SessionStartRequest {
            agent_id: "bench-agent".to_string(),
            intent: "warm listing".to_string(),
            model_name: None,
            base_ref: None,
        })
        .unwrap();

    c.bench_function("cold_start/discover_and_session_list", |b| {
        b.iter(|| {
            let ctx = discover_repo(black_box(&root)).unwrap();
            let be = DirectBackend::new(ctx, cfg.clone());
            let sessions = be.session_list(false).unwrap();
            black_box(sessions);
        });
    });
}

fn bench_checkpoint_create(c: &mut Criterion) {
    let (dir, cfg) = setup_repo(30);
    let ctx = discover_repo(dir.path()).unwrap();
    let backend = DirectBackend::new(ctx, cfg);

    let session = backend
        .session_start(SessionStartRequest {
            agent_id: "ckpt-agent".to_string(),
            intent: "checkpoint throughput".to_string(),
            model_name: None,
            base_ref: None,
        })
        .unwrap();
    let wt_file = Path::new(&session.session.worktree_path).join("src/modules/mod_000.rs");
    let seq = AtomicU64::new(0);

    c.bench_function("gix/checkpoint_create", |b| {
        b.iter(|| {
            let n = seq.fetch_add(1, Ordering::Relaxed);
            fs::write(
                &wt_file,
                format!(
                    "//! @ag:role Synthetic module 0 updated at iteration {n}.\n\
                     pub struct Service0 {{ pub id: u64 }}\n\
                     impl Service0 {{ pub fn execute(&self, input: u64) -> u64 {{ self.id + input + {n} }} }}\n"
                ),
            )
            .unwrap();
            let ckpt = backend
                .checkpoint_create(CheckpointCreateRequest {
                    session_id: session.session.id.clone(),
                    intent_note: format!("iteration {n}"),
                })
                .unwrap();
            black_box(ckpt);
        });
    });
}

fn bench_repo_map(c: &mut Criterion) {
    let (dir, cfg) = setup_repo(60);
    let ctx = discover_repo(dir.path()).unwrap();
    let backend = DirectBackend::new(ctx, cfg);

    c.bench_function("repo_map/header_scan_60_files", |b| {
        b.iter(|| {
            let report = backend
                .repo_map(MapOptions {
                    write: false,
                    check: false,
                    include_leases: true,
                })
                .unwrap();
            black_box(report);
        });
    });
}

fn bench_sqlite_lease_claim_and_check(c: &mut Criterion) {
    let (dir, cfg) = setup_repo(12);
    let ctx = discover_repo(dir.path()).unwrap();
    let backend = DirectBackend::new(ctx, cfg);

    let session = backend
        .session_start(SessionStartRequest {
            agent_id: "lease-agent".to_string(),
            intent: "lease throughput".to_string(),
            model_name: None,
            base_ref: None,
        })
        .unwrap();

    c.bench_function("sqlite/lease_claim_and_list", |b| {
        b.iter(|| {
            let claim = backend
                .lease_claim(LeaseClaimRequest {
                    session_id: session.session.id.clone(),
                    files: vec!["src/modules/mod_001.rs".to_string()],
                    symbols: vec!["Service1".to_string()],
                    intent: "benchmark renewal".to_string(),
                    ttl_s: 300,
                    strict: false,
                })
                .unwrap();
            let listed = backend.lease_list(Some("src/modules/mod_001.rs")).unwrap();
            black_box((claim, listed));
        });
    });
}

fn bench_shadow_merge_check(c: &mut Criterion) {
    let (dir, cfg) = setup_repo(24);
    let ctx = discover_repo(dir.path()).unwrap();
    let backend = DirectBackend::new(ctx, cfg);

    let sess_a = backend
        .session_start(SessionStartRequest {
            agent_id: "agent-a".to_string(),
            intent: "shadow a".to_string(),
            model_name: None,
            base_ref: None,
        })
        .unwrap();
    let sess_b = backend
        .session_start(SessionStartRequest {
            agent_id: "agent-b".to_string(),
            intent: "shadow b".to_string(),
            model_name: None,
            base_ref: None,
        })
        .unwrap();

    // Disjoint edits across two active worktrees so shadow merge builds real in-memory trees.
    fs::write(
        Path::new(&sess_a.session.worktree_path).join("src/modules/mod_002.rs"),
        "//! @ag:role Edited by agent A.\npub fn a_fn() -> u32 { 1 }\n",
    )
    .unwrap();
    fs::write(
        Path::new(&sess_b.session.worktree_path).join("src/modules/mod_003.rs"),
        "//! @ag:role Edited by agent B.\npub fn b_fn() -> u32 { 2 }\n",
    )
    .unwrap();
    let _ = backend
        .checkpoint_create(CheckpointCreateRequest {
            session_id: sess_a.session.id.clone(),
            intent_note: "agent a change".to_string(),
        })
        .unwrap();
    let _ = backend
        .checkpoint_create(CheckpointCreateRequest {
            session_id: sess_b.session.id.clone(),
            intent_note: "agent b change".to_string(),
        })
        .unwrap();

    c.bench_function("shadow_merge/two_active_sessions", |b| {
        b.iter(|| {
            let report = backend.check_conflicts(None).unwrap();
            black_box(report);
        });
    });
}

criterion_group!(
    ag_benches,
    bench_repo_discover_and_session_list,
    bench_checkpoint_create,
    bench_repo_map,
    bench_sqlite_lease_claim_and_check,
    bench_shadow_merge_check
);
criterion_main!(ag_benches);
