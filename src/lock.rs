//! Keeps two vttctl commands from changing an installation at the same
//! time (port of `internal/lock`). The CLI, `/admin` jobs (containers that
//! mount the home at the same path) and the scheduled units all take the
//! same `flock(2)` on `~/.vttctl/vttctl.lock`, through
//! [`std::fs::File::try_lock`]. The kernel drops it when the process ends,
//! even if it is killed, so a stale lock cannot remain.

use std::fmt;
use std::fs::{File, OpenOptions, TryLockError};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

/// The start of the message shown when another command holds the lock.
pub const BUSY: &str = "another vttctl command is changing this installation";

/// Why the lock could not be taken.
#[derive(Debug)]
pub enum LockError {
    /// Another command holds it; `holder` is what that command wrote.
    Busy {
        /// "<command>, pid <n>, since <time>", or empty.
        holder: String,
    },
    /// The lock file could not be opened or locked.
    Io {
        /// What failed, e.g. "open /home/x/.vttctl/vttctl.lock".
        what: String,
        /// The underlying error.
        source: io::Error,
    },
}

impl LockError {
    /// Whether another command holds the lock.
    pub fn is_busy(&self) -> bool {
        matches!(self, LockError::Busy { .. })
    }
}

impl fmt::Display for LockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LockError::Busy { holder } if holder.is_empty() => {
                write!(f, "{BUSY}; wait for it to finish")
            }
            LockError::Busy { holder } => write!(f, "{BUSY} ({holder}); wait for it to finish"),
            LockError::Io { what, source } => write!(f, "{what}: {source}"),
        }
    }
}

impl std::error::Error for LockError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            LockError::Io { source, .. } => Some(source),
            LockError::Busy { .. } => None,
        }
    }
}

/// A held lock, released when dropped.
#[derive(Debug)]
pub struct Lock {
    file: File,
}

impl Drop for Lock {
    /// Unlocks explicitly: closing the descriptor is not enough while a
    /// child process another thread is starting still has a copy of it
    /// (between fork and exec), and the next command would find it busy.
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

/// Take the lock at `path` without waiting. `holder` describes the command
/// (e.g. "restore foo.tar") and is shown to whoever finds the lock taken.
pub fn acquire(path: &Path, holder: &str) -> Result<Lock, LockError> {
    let io_err = |what: &str, source| LockError::Io { what: format!("{what} {}", path.display()), source };
    let mut f = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)
        .map_err(|e| io_err("open", e))?;
    match f.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => {
            let mut b = Vec::new();
            let _ = (&f).take(512).read_to_end(&mut b);
            return Err(LockError::Busy { holder: String::from_utf8_lossy(&b).trim().to_string() });
        }
        Err(TryLockError::Error(e)) => return Err(io_err("lock", e)),
    }
    let info = format!("{holder}, pid {}, since {}\n", std::process::id(), crate::logx::local_now());
    if f.set_len(0).is_ok() && f.seek(SeekFrom::Start(0)).is_ok() {
        let _ = f.write_all(info.as_bytes());
    }
    Ok(Lock { file: f })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn acquire_is_exclusive() {
        let dir = std::env::temp_dir().join(format!("vttctl-rs-lock-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("vttctl.lock");
        let l = acquire(&path, "restore foo.tar").unwrap();
        // A second open file description conflicts even in the same
        // process, as another vttctl process (or a /admin job) would.
        let err = acquire(&path, "backup").unwrap_err();
        assert!(err.is_busy(), "{err}");
        let msg = err.to_string();
        assert!(msg.starts_with(BUSY) && msg.contains("restore foo.tar") && msg.contains("pid"), "{msg}");
        // A copy of the descriptor, as a child holds between fork and exec,
        // does not keep the lock.
        let copy = l.file.try_clone().unwrap();
        drop(l);
        let _l2 = acquire(&path, "backup").expect("after release");
        drop(copy);
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
