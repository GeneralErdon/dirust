//! Move one file: atomic rename, or a verified copy across devices.

use std::ffi::OsStr;
use std::io;
use std::path::Path;

use super::FileSystem;

/// How the file got to its destination.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MoveOutcome {
    /// Same filesystem: atomic no-replace rename.
    Renamed,
    /// Different filesystems: copied, hash-verified, renamed into place, source removed.
    CopiedAcrossDevices,
}

/// Why a move did not happen (or did not finish).
#[derive(thiserror::Error, Debug)]
pub enum MoveError {
    /// Something already exists at the destination; nothing was changed.
    #[error("destination exists")]
    AlreadyExists,
    /// The copy's hash differed from the source; the copy was removed.
    #[error("copy verification failed")]
    VerifyFailed,
    /// Any other I/O failure. The source is never removed unless the
    /// destination is complete and durable.
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// Move `from` to `to` without ever replacing an existing entry.
///
/// Across devices: copy to `to.parent()/temp_name`, compare BLAKE3 hashes,
/// no-replace rename into place, fsync the directory, and only then remove
/// the source. On failure before the source removal, the copy is deleted.
pub fn move_file(
    fs: &dyn FileSystem,
    from: &Path,
    to: &Path,
    temp_name: &OsStr,
) -> Result<MoveOutcome, MoveError> {
    match fs.rename_noreplace(from, to) {
        Ok(()) => Ok(MoveOutcome::Renamed),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Err(MoveError::AlreadyExists),
        Err(e) if e.kind() == io::ErrorKind::CrossesDevices => {
            copy_across(fs, from, to, temp_name).map(|()| MoveOutcome::CopiedAcrossDevices)
        }
        Err(e) => Err(MoveError::Io(e)),
    }
}

fn copy_across(
    fs: &dyn FileSystem,
    from: &Path,
    to: &Path,
    temp_name: &OsStr,
) -> Result<(), MoveError> {
    let parent = to
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "destination has no parent"))?;
    let tmp = parent.join(temp_name);

    if let Err(e) = fs.copy_preserving(from, &tmp) {
        // AlreadyExists means the temp name belongs to a previous run: not ours to remove.
        if e.kind() != io::ErrorKind::AlreadyExists {
            let _ = fs.remove_file(&tmp);
        }
        return Err(MoveError::Io(e));
    }

    let verified = match (fs.hash_file(from), fs.hash_file(&tmp)) {
        (Ok(a), Ok(b)) => a == b,
        (Err(e), _) | (_, Err(e)) => {
            let _ = fs.remove_file(&tmp);
            return Err(MoveError::Io(e));
        }
    };
    if !verified {
        let _ = fs.remove_file(&tmp);
        return Err(MoveError::VerifyFailed);
    }

    if let Err(e) = fs.rename_noreplace(&tmp, to) {
        let _ = fs.remove_file(&tmp);
        return Err(if e.kind() == io::ErrorKind::AlreadyExists {
            MoveError::AlreadyExists
        } else {
            MoveError::Io(e)
        });
    }

    if let Err(e) = fs.sync_dir(parent) {
        // The destination may not survive a crash: roll back to the source.
        let _ = fs.remove_file(to);
        return Err(MoveError::Io(e));
    }

    // The destination is complete, verified and durable. If removing the source
    // fails, both copies remain and the error is reported (no data lost).
    fs.remove_file(from)?;
    Ok(())
}
