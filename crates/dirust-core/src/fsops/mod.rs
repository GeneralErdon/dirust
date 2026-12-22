//! Filesystem access behind a small trait, so tests can inject faults.

use std::io;
use std::path::{Path, PathBuf};

use crate::plan::FileStamp;

pub(crate) mod disk;
pub mod mover;
mod noreplace;
mod real;

#[cfg(any(test, feature = "test-util"))]
pub mod faulty;

pub use real::RealFs;

/// Open `path` for reading only if it is a regular file (symlinks are
/// followed). A FIFO, socket or device would block `open` or never end, so
/// it is refused with `InvalidInput` before opening.
pub fn open_regular(path: &Path) -> io::Result<std::fs::File> {
    if !std::fs::metadata(path)?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    std::fs::File::open(path)
}

#[cfg(all(unix, feature = "test-util"))]
#[doc(hidden)]
pub use noreplace::link_then_unlink;

/// What a path is, without following symlinks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    /// Regular file.
    File,
    /// Directory.
    Dir,
    /// Symbolic link (never followed).
    Symlink,
    /// Anything else (socket, device, fifo…).
    Other,
}

/// The filesystem operations the engine needs.
pub trait FileSystem: Send + Sync {
    /// lstat: never follows symlinks.
    fn entry(&self, path: &Path) -> io::Result<(EntryKind, FileStamp)>;
    /// Whether anything (even a dangling symlink) exists at `path`.
    fn exists_no_follow(&self, path: &Path) -> io::Result<bool>;
    /// Single level; `AlreadyExists` if present.
    fn create_dir(&self, path: &Path) -> io::Result<()>;
    /// Atomic, never replaces: `AlreadyExists` if `to` exists, `CrossesDevices` across filesystems.
    fn rename_noreplace(&self, from: &Path, to: &Path) -> io::Result<()>;
    /// Creates `to` with create_new, copies bytes, permissions and mtime, fsyncs.
    /// On failure, leaves nothing behind that it created.
    fn copy_preserving(&self, from: &Path, to: &Path) -> io::Result<()>;
    /// Full BLAKE3 hash of the file's content.
    fn hash_file(&self, path: &Path) -> io::Result<blake3::Hash>;
    /// Whether the bytes of `part` are a prefix of (or equal to) the bytes of `full`.
    fn is_prefix_of(&self, part: &Path, full: &Path) -> io::Result<bool>;
    /// Remove a file (or symlink).
    fn remove_file(&self, path: &Path) -> io::Result<()>;
    /// rmdir: fails if not empty.
    fn remove_empty_dir(&self, path: &Path) -> io::Result<()>;
    /// Durably persist directory entries (open the dir and flush it; on Windows
    /// with FILE_FLAG_BACKUP_SEMANTICS + FlushFileBuffers).
    fn sync_dir(&self, path: &Path) -> io::Result<()>;
    /// Resolve symlinks into an absolute path (plain form, no `\\?\` on Windows disks).
    fn canonicalize(&self, path: &Path) -> io::Result<PathBuf>;
}
