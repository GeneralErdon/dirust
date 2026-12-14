//! One apply at a time: an exclusive lock file in the data dir.

use std::fs::{File, TryLockError};
use std::io;
use std::path::Path;

/// Held for the whole apply; released on drop.
#[derive(Debug)]
pub struct ApplyLock {
    _file: File,
}

/// Why the lock could not be taken.
#[derive(thiserror::Error, Debug)]
pub enum LockError {
    /// Another dirust process holds it.
    #[error("another dirust apply is running")]
    Busy,
    /// The lock file could not be created or locked.
    #[error("cannot use the apply lock: {0}")]
    Io(#[from] io::Error),
}

impl ApplyLock {
    /// Create `path` (and its parent dirs) if needed and lock it exclusively without waiting.
    pub fn acquire(path: &Path) -> Result<ApplyLock, LockError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let file = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path)?;
        match file.try_lock() {
            Ok(()) => Ok(ApplyLock { _file: file }),
            Err(TryLockError::WouldBlock) => Err(LockError::Busy),
            Err(TryLockError::Error(e)) => Err(LockError::Io(e)),
        }
    }
}
