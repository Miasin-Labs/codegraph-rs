//! An exclusive OS file lock: one sync per layer and project, one MIR driver build per stamp.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, Write};
use std::path::Path;

/// An exclusive OS file lock (`flock`), released when dropped or when the
/// holding process dies: a crashed sync never leaves the layer locked.
#[derive(Debug)]
pub struct StoreLock {
    _file: File,
}

impl StoreLock {
    /// Take the lock at `path` without waiting; `Ok(None)` when another
    /// process (or another handle in this one) holds it.
    pub fn try_acquire(path: &Path) -> io::Result<Option<StoreLock>> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path)?;
        match file.try_lock() {
            Ok(()) => {
                // Diagnostics only: who holds it.
                let _ = file.set_len(0);
                let _ = write!(file, "{}", std::process::id());
                Ok(Some(StoreLock { _file: file }))
            }
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(error)) => Err(error),
        }
    }

    /// Whether a live process holds the lock at `path`. Never creates the
    /// file: a missing lock file is an unheld lock.
    pub fn is_held(path: &Path) -> bool {
        let Ok(file) = OpenOptions::new().read(true).open(path) else {
            return false;
        };
        match file.try_lock_shared() {
            Ok(()) => {
                let _ = file.unlock();
                false
            }
            Err(TryLockError::WouldBlock) => true,
            Err(TryLockError::Error(_)) => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_held_lock_excludes_other_handles_until_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("locks/x.lock");
        assert!(!StoreLock::is_held(&path));
        let first = StoreLock::try_acquire(&path).unwrap().expect("free lock");
        assert!(StoreLock::is_held(&path));
        assert!(StoreLock::try_acquire(&path).unwrap().is_none());
        drop(first);
        assert!(!StoreLock::is_held(&path));
    }
}
