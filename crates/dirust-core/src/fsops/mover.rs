//! Move one file: atomic rename, or a verified copy across devices.

use std::ffi::OsStr;
use std::io;
use std::path::Path;

use super::{Copied, FileSystem};

/// How the file got to its destination.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MoveOutcome {
    /// Same filesystem: atomic no-replace rename.
    Renamed,
    /// Different filesystems: copied, hash-verified, renamed into place, source removed.
    CopiedAcrossDevices(Copied),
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
    /// The source was edited or replaced while it was being copied; it was
    /// kept and the copy removed.
    #[error("the source changed while it was being copied")]
    SourceChanged,
    /// Any other I/O failure. The source is never removed unless the
    /// destination is complete and durable.
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// Move `from` to `to` without ever replacing an existing entry.
///
/// Across devices: copy to `to.parent()/temp_name`, compare BLAKE3 hashes,
/// no-replace rename into place, fsync the directory, check that the source is
/// still the file that was copied, and only then remove it. On failure before the source removal, the copy is deleted.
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
            copy_across(fs, from, to, temp_name).map(MoveOutcome::CopiedAcrossDevices)
        }
        Err(e) => Err(MoveError::Io(e)),
    }
}

fn copy_across(
    fs: &dyn FileSystem,
    from: &Path,
    to: &Path,
    temp_name: &OsStr,
) -> Result<Copied, MoveError> {
    let parent = to
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "destination has no parent"))?;
    let tmp = parent.join(temp_name);

    let before = fs.identity(from)?;
    // copy_preserving removes its own partial copy on failure, and may fail
    // before creating anything: whatever is at `tmp` now is not ours.
    let copied = fs.copy_preserving(from, &tmp)?;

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

    // Verifying takes a while for a big file: whatever another program saved
    // in the source meanwhile exists only there.
    match fs.identity(from) {
        Ok(now) if now == before => {}
        Ok(_) => {
            let _ = fs.remove_file(to);
            return Err(MoveError::SourceChanged);
        }
        // Someone else removed it: the copy may be the last one, keep it.
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(copied),
        Err(e) => return Err(MoveError::Io(e)),
    }

    // The destination is complete, verified and durable. If removing the source
    // fails, both copies remain and the error is reported (no data lost).
    fs.remove_file(from)?;
    Ok(copied)
}
