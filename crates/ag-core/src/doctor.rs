//! @ag:role System health diagnostics (`ag doctor [--config] [--fix]`) across Git, SQLite, worktrees, and config.
//! @ag:gotcha `ag doctor --config` must return a valid report even before `ag init` or outside a Git repo.

use ag_types::{AgResult, CheckStatus, CompileFeatures, DoctorCheck, DoctorReport, ResolvedConfig};
use std::collections::BTreeSet;
use std::path::Path;

use crate::repo::{discover_repo, is_ag_excluded};
use crate::store::migrations::LATEST_SCHEMA_VERSION;
use crate::store::Store;

/// Options controlling `ag doctor` behavior.
#[derive(Debug, Clone, Copy, Default)]
pub struct DoctorOptions {
    pub include_config: bool,
    pub apply_fix: bool,
}

/// Runs repository, SQLite, worktree, daemon, and repo-map health checks.
///
/// # Errors
/// Returns an error only on unexpected internal failures; missing repo/init conditions are reported as checks.
#[allow(clippy::too_many_lines)]
pub fn run_doctor(
    start_dir: &Path,
    resolved: &ResolvedConfig,
    compile_features: CompileFeatures,
    opts: DoctorOptions,
) -> AgResult<DoctorReport> {
    let span = tracing::info_span!(
        "doctor_run",
        backend = "direct",
        op = "doctor.run",
        include_config = opts.include_config,
        apply_fix = opts.apply_fix
    );
    let _enter = span.enter();

    let mut checks = Vec::new();
    let mut fixes_applied = Vec::new();

    let Ok(ctx) = discover_repo(start_dir) else {
        checks.push(DoctorCheck {
            name: "git_repo".to_string(),
            status: CheckStatus::Fail,
            message: format!("Not inside a Git repository: {}", start_dir.display()),
            hint: Some("Run inside a Git repository or run `git init` first.".to_string()),
        });
        return Ok(DoctorReport {
            healthy: false,
            repo_root: None,
            compile_features,
            checks,
            fixes_applied,
            config: opts.include_config.then(|| resolved.entries()),
        });
    };

    checks.push(DoctorCheck {
        name: "git_repo".to_string(),
        status: CheckStatus::Ok,
        message: format!("Git repository detected at {}", ctx.repo_root.display()),
        hint: None,
    });

    // Check .git/info/exclude
    match is_ag_excluded(&ctx.exclude_path) {
        Ok(true) => checks.push(DoctorCheck {
            name: "git_exclude".to_string(),
            status: CheckStatus::Ok,
            message: format!(".ag/ is excluded in {}", ctx.exclude_path.display()),
            hint: None,
        }),
        Ok(false) => {
            if opts.apply_fix {
                if crate::repo::ensure_git_exclude(&ctx.exclude_path).is_ok() {
                    fixes_applied.push(format!("Added `.ag/` to {}", ctx.exclude_path.display()));
                    checks.push(DoctorCheck {
                        name: "git_exclude".to_string(),
                        status: CheckStatus::Ok,
                        message: format!("Added .ag/ to {}", ctx.exclude_path.display()),
                        hint: None,
                    });
                }
            } else {
                checks.push(DoctorCheck {
                    name: "git_exclude".to_string(),
                    status: CheckStatus::Warn,
                    message: format!(".ag/ is missing from {}", ctx.exclude_path.display()),
                    hint: Some("Run `ag init` or `ag doctor --fix`.".to_string()),
                });
            }
        }
        Err(err) => checks.push(DoctorCheck {
            name: "git_exclude".to_string(),
            status: CheckStatus::Fail,
            message: err.to_string(),
            hint: None,
        }),
    }

    // Check .ag/ directory and state.db
    let mut active_sessions = BTreeSet::new();
    if ctx.db_path.is_file() {
        match Store::open(&ctx.db_path, resolved.config.limits.sqlite_cache_kb) {
            Ok(store) => {
                if opts.apply_fix {
                    if let Ok(pruned) = store.prune_expired_output_blobs() {
                        if pruned > 0 {
                            fixes_applied.push(format!("Pruned {pruned} expired output_blobs"));
                        }
                    }
                    if let Ok((_busy, _log, ckpt)) = store.wal_checkpoint_passive() {
                        fixes_applied.push(format!("Checkpointed SQLite WAL ({ckpt} frames)"));
                    }
                }

                if let Ok(ids) = store.active_session_ids() {
                    active_sessions.extend(ids);
                }

                match store.diagnostics() {
                    Ok(diag) => {
                        let db_bytes = file_len_or_zero(&ctx.db_path);
                        let wal_bytes = file_len_or_zero(&ctx.ag_dir.join("state.db-wal"));
                        let db_status = if diag.quick_check_ok
                            && diag.schema_version == LATEST_SCHEMA_VERSION
                        {
                            CheckStatus::Ok
                        } else if diag.quick_check_ok {
                            CheckStatus::Warn
                        } else {
                            CheckStatus::Fail
                        };

                        checks.push(DoctorCheck {
                            name: "sqlite_store".to_string(),
                            status: db_status,
                            message: format!(
                                "schema=v{}, journal={}, quick_check={}, db={}B, wal={}B, output_blobs={} ({}B)",
                                diag.schema_version,
                                diag.journal_mode,
                                if diag.quick_check_ok { "ok" } else { "failed" },
                                db_bytes,
                                wal_bytes,
                                diag.output_blobs_count,
                                diag.output_blobs_bytes
                            ),
                            hint: (diag.schema_version < LATEST_SCHEMA_VERSION)
                                .then(|| "Run `ag init` to apply pending schema migrations.".to_string()),
                        });

                        let lease_status = if diag.expired_leases > 0 {
                            CheckStatus::Warn
                        } else {
                            CheckStatus::Ok
                        };
                        checks.push(DoctorCheck {
                            name: "leases".to_string(),
                            status: lease_status,
                            message: format!(
                                "active={}, expired={}",
                                diag.active_leases, diag.expired_leases
                            ),
                            hint: None,
                        });
                    }
                    Err(err) => checks.push(DoctorCheck {
                        name: "sqlite_store".to_string(),
                        status: CheckStatus::Fail,
                        message: format!("SQLite diagnostics failed: {err}"),
                        hint: Some("Check `.ag/state.db` permissions or integrity.".to_string()),
                    }),
                }
            }
            Err(err) => checks.push(DoctorCheck {
                name: "sqlite_store".to_string(),
                status: CheckStatus::Fail,
                message: format!("Failed to open `.ag/state.db`: {err}"),
                hint: Some("Run `ag init` to initialize the store.".to_string()),
            }),
        }
    } else {
        checks.push(DoctorCheck {
            name: "sqlite_store".to_string(),
            status: CheckStatus::Warn,
            message: format!("State DB not initialized at {}", ctx.db_path.display()),
            hint: Some("Run `ag init` to initialize `.ag/state.db`.".to_string()),
        });
    }

    // Check orphaned worktrees under .ag/worktrees/
    let worktrees_dir = ctx.ag_dir.join("worktrees");
    if worktrees_dir.is_dir() {
        let mut orphaned = Vec::new();
        if let Ok(entries) = std::fs::read_dir(&worktrees_dir) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                if !active_sessions.contains(&name) {
                    orphaned.push(name);
                }
            }
        }
        if orphaned.is_empty() {
            checks.push(DoctorCheck {
                name: "worktrees".to_string(),
                status: CheckStatus::Ok,
                message: "No orphaned worktrees found".to_string(),
                hint: None,
            });
        } else {
            checks.push(DoctorCheck {
                name: "worktrees".to_string(),
                status: CheckStatus::Warn,
                message: format!(
                    "Found {} orphaned worktree(s): {}",
                    orphaned.len(),
                    orphaned.join(", ")
                ),
                hint: Some("Inspect `.ag/worktrees/` and prune stale directories.".to_string()),
            });
        }
    } else {
        checks.push(DoctorCheck {
            name: "worktrees".to_string(),
            status: CheckStatus::Ok,
            message: "No worktrees directory created yet".to_string(),
            hint: None,
        });
    }

    // Check daemon lock / socket / pid staleness
    let sock_path = ctx.ag_dir.join("daemon.sock");
    let pid_path = ctx.ag_dir.join("daemon.pid");
    let lock_path = ctx.ag_dir.join("daemon.lock");
    let lock_held = is_daemon_lock_held(&lock_path);

    if lock_held {
        checks.push(DoctorCheck {
            name: "daemon".to_string(),
            status: CheckStatus::Ok,
            message: format!("Daemon lock active at {}", lock_path.display()),
            hint: None,
        });
    } else if sock_path.exists() || pid_path.exists() {
        if opts.apply_fix {
            if sock_path.exists() && std::fs::remove_file(&sock_path).is_ok() {
                fixes_applied.push(format!("Removed stale socket {}", sock_path.display()));
            }
            if pid_path.exists() && std::fs::remove_file(&pid_path).is_ok() {
                fixes_applied.push(format!("Removed stale PID file {}", pid_path.display()));
            }
            checks.push(DoctorCheck {
                name: "daemon".to_string(),
                status: CheckStatus::Ok,
                message: "Cleaned stale daemon socket/PID files".to_string(),
                hint: None,
            });
        } else {
            checks.push(DoctorCheck {
                name: "daemon".to_string(),
                status: CheckStatus::Warn,
                message:
                    "Stale `.ag/daemon.sock` or `.ag/daemon.pid` found with no live daemon lock"
                        .to_string(),
                hint: Some("Run `ag doctor --fix` to clean stale daemon files.".to_string()),
            });
        }
    } else {
        checks.push(DoctorCheck {
            name: "daemon".to_string(),
            status: CheckStatus::Ok,
            message: "Daemon not running (standalone direct mode active)".to_string(),
            hint: None,
        });
    }

    // Check repo_map status (drift + missing @ag:role count; zero-cost skip if disabled)
    if resolved.config.features.repo_map && compile_features.repo_map {
        #[cfg(feature = "repo-map")]
        {
            match crate::map::generate_repo_map(
                &ctx,
                &resolved.config,
                None,
                ag_types::MapOptions {
                    write: false,
                    check: true,
                    include_leases: false,
                },
            ) {
                Ok(map_report) => {
                    let missing = map_report.missing_annotations.len();
                    let status = if map_report.drift_detected
                        || (resolved.config.repo_map.require_annotations && missing > 0)
                    {
                        CheckStatus::Warn
                    } else {
                        CheckStatus::Ok
                    };
                    let drift_label = if map_report.drift_detected {
                        "drift detected"
                    } else {
                        "up-to-date"
                    };
                    checks.push(DoctorCheck {
                        name: "repo_map".to_string(),
                        status,
                        message: format!(
                            "`{}` {drift_label} (tracked={}, missing @ag:role={missing})",
                            resolved.config.repo_map.output_path, map_report.total_tracked_files
                        ),
                        hint: map_report.drift_detected.then(|| {
                            "Run `ag map --write` to regenerate deterministic blocks.".to_string()
                        }),
                    });
                }
                Err(err) => checks.push(DoctorCheck {
                    name: "repo_map".to_string(),
                    status: CheckStatus::Warn,
                    message: format!("Repo-map check skipped: {err}"),
                    hint: None,
                }),
            }
        }
        #[cfg(not(feature = "repo-map"))]
        checks.push(DoctorCheck {
            name: "repo_map".to_string(),
            status: CheckStatus::Skipped,
            message: "repo-map not compiled into this binary".to_string(),
            hint: None,
        });
    } else {
        tracing::trace!(feature = "repo_map", "skipped disabled hook");
        checks.push(DoctorCheck {
            name: "repo_map".to_string(),
            status: CheckStatus::Skipped,
            message: "repo_map feature disabled".to_string(),
            hint: None,
        });
    }

    let healthy = checks.iter().all(|c| c.status != CheckStatus::Fail);

    Ok(DoctorReport {
        healthy,
        repo_root: Some(ctx.repo_root.display().to_string()),
        compile_features,
        checks,
        fixes_applied,
        config: opts.include_config.then(|| resolved.entries()),
    })
}

fn file_len_or_zero(path: &Path) -> u64 {
    std::fs::metadata(path).map_or(0, |m| m.len())
}

fn is_daemon_lock_held(lock_path: &Path) -> bool {
    if !lock_path.exists() {
        return false;
    }
    let Ok(file) = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(lock_path)
    else {
        return false;
    };
    match file.try_lock() {
        Ok(()) => {
            let _ = file.unlock();
            false
        }
        Err(std::fs::TryLockError::WouldBlock) => true,
        Err(std::fs::TryLockError::Error(_)) => false,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use ag_types::{CliConfigOverrides, Config};
    use std::collections::BTreeMap;
    use tempfile::TempDir;

    #[test]
    fn doctor_reports_healthy_after_init() {
        let dir = TempDir::new().unwrap();
        let _repo = gix::init(dir.path()).unwrap();

        let resolved =
            Config::load_with_sources(None, None, &BTreeMap::new(), &CliConfigOverrides::default())
                .unwrap();

        crate::repo::init_repo(dir.path(), &resolved.config).unwrap();

        let report = run_doctor(
            dir.path(),
            &resolved,
            crate::core_compile_features(false, false),
            DoctorOptions {
                include_config: true,
                apply_fix: false,
            },
        )
        .unwrap();

        assert!(report.healthy);
        assert!(report.config.is_some());
        assert_eq!(report.config.unwrap().len(), 35);
    }
}
