//! The only way to open the journal for writing: lock → journal → reconcile.

use std::path::Path;

use crate::fsops::FileSystem;
use crate::journal::lock::{ApplyLock, LockError};
use crate::journal::{Journal, JournalError};
use crate::paths::AppDirs;

/// Holding a `Session` proves the apply lock is held.
#[derive(Debug)]
pub struct Session {
    journal: Journal,
    _lock: ApplyLock,
}

/// Why a session could not start.
#[derive(thiserror::Error, Debug)]
pub enum SessionError {
    /// Another dirust apply holds the lock.
    #[error("another dirust apply is running")]
    Locked,
    /// The journal (or the lock file) cannot be used.
    #[error(transparent)]
    Journal(#[from] JournalError),
}

impl Session {
    /// Open the session in the standard data dir.
    pub fn open(dirs: &AppDirs, fs: &dyn FileSystem) -> Result<Session, SessionError> {
        Session::open_at(&dirs.lock_path(), &dirs.journal_path(), fs)
    }

    /// Open with explicit paths: take the lock first, then the journal.
    pub fn open_at(
        lock_path: &Path,
        journal_path: &Path,
        _fs: &dyn FileSystem,
    ) -> Result<Session, SessionError> {
        let lock = match ApplyLock::acquire(lock_path) {
            Ok(lock) => lock,
            Err(LockError::Busy) => return Err(SessionError::Locked),
            Err(LockError::Io(e)) => {
                return Err(SessionError::Journal(JournalError::Unavailable(format!(
                    "apply lock: {e}"
                ))));
            }
        };
        let journal = Journal::open(journal_path)?;
        Ok(Session {
            journal,
            _lock: lock,
        })
    }

    /// Read access to the journal.
    pub fn journal(&self) -> &Journal {
        &self.journal
    }

    /// Write access to the journal.
    pub fn journal_mut(&mut self) -> &mut Journal {
        &mut self.journal
    }
}
