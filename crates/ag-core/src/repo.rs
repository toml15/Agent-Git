//! @ag:role Pure-Rust gix repository discovery, .git/info/exclude management, and `ag init` workflow.
//! @ag:gotcha Never shell out to `git` for repo discovery; use gix in-process and never mutate user .gitignore.

use ag_types::config::DEFAULT_CONFIG_TOML;
use ag_types::{AgError, AgResult, Config, InitReport};
use std::path::{Path, PathBuf};

use crate::store::Store;

/// Resolved paths for a Git repository and its `.ag/` runtime directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoContext {
    pub repo_root: PathBuf,
    pub git_dir: PathBuf,
    pub common_dir: PathBuf,
    pub ag_dir: PathBuf,
    pub db_path: PathBuf,
    pub config_path: PathBuf,
    pub exclude_path: PathBuf,
}

/// Discovers the enclosing Git repository in-process using lightweight `gix::discover::upwards`.
///
/// Avoids parsing global/system Git config or opening packfiles on the CLI cold-start hot path.
///
/// # Errors
/// Returns [`AgError::NotAGitRepo`] if `start_dir` is not inside a Git working tree.
pub fn discover_repo(start_dir: &Path) -> AgResult<RepoContext> {
    let span = tracing::info_span!(
        "repo_discover",
        backend = "direct",
        op = "repo.discover",
        start_dir = %start_dir.display()
    );
    let _enter = span.enter();

    let (repo_path, _trust) =
        gix::discover::upwards(start_dir).map_err(|_| AgError::NotAGitRepo {
            path: start_dir.display().to_string(),
        })?;

    let (git_dir, work_dir) = repo_path.into_repository_and_work_tree_directories();
    let repo_root = work_dir.ok_or_else(|| AgError::NotAGitRepo {
        path: format!("{} (bare repository is not supported)", start_dir.display()),
    })?;

    let common_dir = resolve_common_dir(&git_dir);
    let ag_dir = repo_root.join(".ag");
    let db_path = ag_dir.join("state.db");
    let config_path = ag_dir.join("config.toml");
    let exclude_path = common_dir.join("info").join("exclude");

    Ok(RepoContext {
        repo_root,
        git_dir,
        common_dir,
        ag_dir,
        db_path,
        config_path,
        exclude_path,
    })
}

fn resolve_common_dir(git_dir: &Path) -> PathBuf {
    let commondir_file = git_dir.join("commondir");
    if let Ok(raw) = std::fs::read_to_string(&commondir_file) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let candidate = Path::new(trimmed);
            let joined = if candidate.is_absolute() {
                candidate.to_path_buf()
            } else {
                git_dir.join(candidate)
            };
            return std::fs::canonicalize(&joined).unwrap_or(joined);
        }
    }
    git_dir.to_path_buf()
}

/// Checks whether `.ag/` is already excluded in `.git/info/exclude`.
///
/// # Errors
/// Returns [`AgError::Io`] if `.git/info/exclude` exists but cannot be read.
pub fn is_ag_excluded(exclude_path: &Path) -> AgResult<bool> {
    if !exclude_path.is_file() {
        return Ok(false);
    }
    let content = std::fs::read_to_string(exclude_path)
        .map_err(|err| AgError::io(format!("reading {}", exclude_path.display()), err))?;

    Ok(content.lines().any(|line| {
        let trimmed = line.trim();
        !trimmed.starts_with('#') && matches!(trimmed, ".ag/" | ".ag" | "/.ag/" | "/.ag")
    }))
}

/// Ensures `.ag/` is listed in `.git/info/exclude` without modifying the user's `.gitignore`.
///
/// Returns `true` if the exclude file was created or updated, `false` if `.ag/` was already present.
///
/// # Errors
/// Returns [`AgError::Io`] if creating directories or writing `.git/info/exclude` fails.
pub fn ensure_git_exclude(exclude_path: &Path) -> AgResult<bool> {
    if is_ag_excluded(exclude_path)? {
        return Ok(false);
    }

    if let Some(parent) = exclude_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|err| AgError::io(format!("creating {}", parent.display()), err))?;
    }

    let mut content = if exclude_path.is_file() {
        std::fs::read_to_string(exclude_path)
            .map_err(|err| AgError::io(format!("reading {}", exclude_path.display()), err))?
    } else {
        String::new()
    };

    if !content.is_empty() && !content.ends_with('\n') {
        content.push('\n');
    }
    content.push_str("# agent-git runtime state\n.ag/\n");

    std::fs::write(exclude_path, content)
        .map_err(|err| AgError::io(format!("writing {}", exclude_path.display()), err))?;

    Ok(true)
}

/// Initializes `.ag/`, SQLite WAL DB + migrations (including `output_blobs`), and `.git/info/exclude`.
///
/// Safe to invoke multiple times (idempotent).
///
/// # Errors
/// Returns [`AgError::NotAGitRepo`], [`AgError::Io`], [`AgError::Storage`], or [`AgError::LockTimeout`].
pub fn init_repo(start_dir: &Path, config: &Config) -> AgResult<InitReport> {
    let span = tracing::info_span!(
        "repo_init",
        backend = "direct",
        op = "repo.init",
        start_dir = %start_dir.display()
    );
    let _enter = span.enter();

    let ctx = discover_repo(start_dir)?;

    let created_ag_dir = !ctx.ag_dir.is_dir();
    if created_ag_dir {
        std::fs::create_dir_all(&ctx.ag_dir)
            .map_err(|err| AgError::io(format!("creating {}", ctx.ag_dir.display()), err))?;
    }

    let created_config = !ctx.config_path.is_file();
    if created_config {
        std::fs::write(&ctx.config_path, DEFAULT_CONFIG_TOML)
            .map_err(|err| AgError::io(format!("writing {}", ctx.config_path.display()), err))?;
    }

    let mut store = Store::open(&ctx.db_path, config.limits.sqlite_cache_kb)?;
    let migrations_applied = store.migrate()?;
    let schema_version = store.schema_version()?;

    let updated_exclude = ensure_git_exclude(&ctx.exclude_path)?;

    tracing::info!(
        repo_root = %ctx.repo_root.display(),
        schema_version,
        created_ag_dir,
        created_config,
        updated_exclude,
        "initialized agent-git repository"
    );

    Ok(InitReport {
        repo_root: ctx.repo_root.display().to_string(),
        ag_dir: ctx.ag_dir.display().to_string(),
        db_path: ctx.db_path.display().to_string(),
        config_path: ctx.config_path.display().to_string(),
        exclude_path: ctx.exclude_path.display().to_string(),
        schema_version,
        created_ag_dir,
        created_config,
        updated_exclude,
        migrations_applied,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn init_repo_creates_ag_dir_db_and_exclude_idempotently() {
        let dir = TempDir::new().unwrap();
        let _repo = gix::init(dir.path()).unwrap();

        let cfg = Config::default();
        let first = init_repo(dir.path(), &cfg).unwrap();
        assert!(first.created_ag_dir);
        assert!(first.created_config);
        assert!(first.updated_exclude);
        assert_eq!(first.schema_version, 1);
        assert_eq!(first.migrations_applied, vec![1]);
        assert!(dir.path().join(".ag").join("state.db").is_file());
        assert!(is_ag_excluded(&dir.path().join(".git/info/exclude")).unwrap());

        // Second init is idempotent
        let second = init_repo(dir.path(), &cfg).unwrap();
        assert!(!second.created_ag_dir);
        assert!(!second.created_config);
        assert!(!second.updated_exclude);
        assert_eq!(second.migrations_applied, Vec::<u32>::new());
    }
}
