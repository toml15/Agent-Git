//! @ag:role Cross-platform IPC endpoint resolution, advisory lockfile helpers, and synchronous client transport.
//! @ag:gotcha Uses `unsafe_code = "forbid"` — Unix Domain Socket on Unix, Named Pipe on Windows, advisory lock via `File::try_lock`.

use ag_types::{AgError, AgResult};
use serde::{Deserialize, Serialize};
use std::fs::{File, OpenOptions, TryLockError};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;
#[cfg(windows)]
use std::time::Instant;

/// Metadata persisted in `.ag/daemon.pid` while the daemon is active.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonPidInfo {
    pub pid: u32,
    pub endpoint: String,
    pub started_at_ms: i64,
}

/// Path to the OS advisory lock file preventing double-start (`.ag/daemon.lock`).
#[must_use]
pub fn lock_file_path(ag_dir: &Path) -> PathBuf {
    ag_dir.join("daemon.lock")
}

/// Path to the daemon PID metadata file (`.ag/daemon.pid`).
#[must_use]
pub fn pid_file_path(ag_dir: &Path) -> PathBuf {
    ag_dir.join("daemon.pid")
}

/// Path to the daemon socket (Unix) or pipe-endpoint marker file (Windows) at `.ag/daemon.sock`.
#[must_use]
pub fn sock_file_path(ag_dir: &Path) -> PathBuf {
    ag_dir.join("daemon.sock")
}

/// Derives the deterministic IPC endpoint for a repository's `.ag/` directory.
#[must_use]
pub fn endpoint_for_repo(ag_dir: &Path) -> String {
    #[cfg(unix)]
    {
        sock_file_path(ag_dir).display().to_string()
    }
    #[cfg(windows)]
    {
        let canonical = std::fs::canonicalize(ag_dir).unwrap_or_else(|_| ag_dir.to_path_buf());
        let normalized = canonical
            .to_string_lossy()
            .to_ascii_lowercase()
            .replace('\\', "/");
        let hash = fnv1a_64(normalized.as_bytes());
        format!(r"\\.\pipe\agent-git-{hash:016x}")
    }
}

#[cfg(windows)]
fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

/// Reads and parses `.ag/daemon.pid` if present and valid.
#[must_use]
pub fn read_pid_info(ag_dir: &Path) -> Option<DaemonPidInfo> {
    let raw = std::fs::read_to_string(pid_file_path(ag_dir)).ok()?;
    serde_json::from_str::<DaemonPidInfo>(&raw).ok()
}

/// Returns `true` if another live daemon currently holds the exclusive advisory lock on `.ag/daemon.lock`.
#[must_use]
pub fn is_lock_held(ag_dir: &Path) -> bool {
    let lock_path = lock_file_path(ag_dir);
    if !lock_path.exists() {
        return false;
    }
    let Ok(file) = OpenOptions::new().read(true).write(true).open(&lock_path) else {
        return false;
    };
    match file.try_lock() {
        Ok(()) => {
            let _ = file.unlock();
            false
        }
        Err(TryLockError::WouldBlock) => true,
        Err(TryLockError::Error(_)) => false,
    }
}

/// Removes stale `.ag/daemon.sock` and `.ag/daemon.pid` files when no live daemon holds `.ag/daemon.lock`.
#[must_use]
pub fn cleanup_stale_files(ag_dir: &Path) -> Vec<String> {
    if is_lock_held(ag_dir) {
        return Vec::new();
    }
    let mut removed = Vec::new();
    let sock = sock_file_path(ag_dir);
    if sock.exists() && std::fs::remove_file(&sock).is_ok() {
        removed.push(format!("Removed stale socket {}", sock.display()));
    }
    let pid = pid_file_path(ag_dir);
    if pid.exists() && std::fs::remove_file(&pid).is_ok() {
        removed.push(format!("Removed stale PID file {}", pid.display()));
    }
    removed
}

/// Acquires the exclusive daemon lock on `.ag/daemon.lock`.
///
/// Returns `Ok(Some(file))` when acquired, or `Ok(None)` if another live daemon holds the lock.
///
/// # Errors
/// Returns [`AgError::Io`] on filesystem failure.
pub fn acquire_daemon_lock(ag_dir: &Path) -> AgResult<Option<File>> {
    std::fs::create_dir_all(ag_dir)
        .map_err(|err| AgError::io(format!("creating {}", ag_dir.display()), err))?;
    let lock_path = lock_file_path(ag_dir);
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|err| AgError::io(format!("opening {}", lock_path.display()), err))?;

    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(err)) => {
            Err(AgError::io(format!("locking {}", lock_path.display()), err))
        }
    }
}

/// Synchronous blocking IPC stream used by [`crate::DaemonBackend`] without initializing `tokio`.
pub struct SyncIpcStream {
    #[cfg(unix)]
    inner: std::os::unix::net::UnixStream,
    #[cfg(windows)]
    inner: File,
}

impl SyncIpcStream {
    /// Connects synchronously to the local repository daemon within `timeout_ms`.
    ///
    /// Fast-fails immediately if `.ag/daemon.sock` is absent (sub-millisecond probe in `auto` mode).
    ///
    /// # Errors
    /// Returns [`AgError::DaemonUnavailable`] if the daemon is not running or refuses connection.
    pub fn connect(ag_dir: &Path, timeout_ms: u64) -> AgResult<Self> {
        let sock_path = sock_file_path(ag_dir);
        if !sock_path.exists() {
            return Err(AgError::DaemonUnavailable {
                message: format!(
                    "daemon socket not found at {} (run `ag daemon start`)",
                    sock_path.display()
                ),
            });
        }

        #[cfg(unix)]
        {
            let stream = std::os::unix::net::UnixStream::connect(&sock_path).map_err(|err| {
                AgError::DaemonUnavailable {
                    message: format!("failed to connect to {}: {err}", sock_path.display()),
                }
            })?;
            let timeout = Duration::from_millis(timeout_ms.max(500));
            let _ = stream.set_read_timeout(Some(timeout));
            let _ = stream.set_write_timeout(Some(timeout));
            Ok(Self { inner: stream })
        }

        #[cfg(windows)]
        {
            let pipe_name = std::fs::read_to_string(&sock_path)
                .map_err(|err| AgError::DaemonUnavailable {
                    message: format!(
                        "failed to read pipe endpoint from {}: {err}",
                        sock_path.display()
                    ),
                })?
                .trim()
                .to_string();
            if pipe_name.is_empty() {
                return Err(AgError::DaemonUnavailable {
                    message: "empty daemon pipe endpoint marker".to_string(),
                });
            }

            let deadline = Instant::now() + Duration::from_millis(timeout_ms.max(20));
            loop {
                match OpenOptions::new().read(true).write(true).open(&pipe_name) {
                    Ok(file) => return Ok(Self { inner: file }),
                    Err(err) => {
                        // ERROR_PIPE_BUSY (231): pipe instance briefly busy between accept() calls; retry until deadline.
                        if err.raw_os_error() == Some(231) && Instant::now() < deadline {
                            std::thread::sleep(Duration::from_millis(2));
                            continue;
                        }
                        return Err(AgError::DaemonUnavailable {
                            message: format!(
                                "failed to connect to daemon pipe `{pipe_name}`: {err}"
                            ),
                        });
                    }
                }
            }
        }
    }

    /// Clears read timeout for long-lived streaming subscriptions (`ag bus poll --follow`).
    pub fn set_streaming_mode(&self) {
        #[cfg(unix)]
        {
            let _ = self.inner.set_read_timeout(None);
        }
    }
}

impl Read for SyncIpcStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.inner.read(buf)
    }
}

impl Write for SyncIpcStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.inner.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}
