//! Filesystem access behind a small trait, so tests can inject faults.

use std::io;
use std::path::{Path, PathBuf};

use crate::plan::FileStamp;

mod attrs;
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

/// Tells whether a file is still the very same one, untouched. Stricter than
/// [`FileStamp`]: a replacement with the same size and date also differs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileIdentity {
    /// Size and modification time.
    pub stamp: FileStamp,
    /// Device, inode and change time (seconds, nanoseconds), where available.
    pub inode: Option<(u64, u64, i64, i64)>,
}

/// What a finished copy could not take along.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Copied {
    /// Some extended attributes (tags, comments, ACLs) could not be kept.
    pub attributes_lost: bool,
}

/// The filesystem operations the engine needs.
pub trait FileSystem: Send + Sync {
    /// lstat: never follows symlinks.
    fn entry(&self, path: &Path) -> io::Result<(EntryKind, FileStamp)>;
    /// Identity of the entry at `path`, never following symlinks.
    fn identity(&self, path: &Path) -> io::Result<FileIdentity>;
    /// Whether anything (even a dangling symlink) exists at `path`.
    fn exists_no_follow(&self, path: &Path) -> io::Result<bool>;
    /// Single level; `AlreadyExists` if present.
    fn create_dir(&self, path: &Path) -> io::Result<()>;
    /// Permission bits of a folder; `None` where the platform has none.
    fn dir_mode(&self, path: &Path) -> io::Result<Option<u32>>;
    /// Like `create_dir`, with exactly these permission bits (ignored where
    /// the platform has none). Never more open than `mode`, not even briefly.
    fn create_dir_with_mode(&self, path: &Path, mode: u32) -> io::Result<()>;
    /// Atomic, never replaces: `AlreadyExists` if `to` exists, `CrossesDevices` across filesystems.
    fn rename_noreplace(&self, from: &Path, to: &Path) -> io::Result<()>;
    /// Creates `to` with create_new, copies bytes, extended attributes,
    /// permissions and mtime, fsyncs. Only the owner can read `to` until its
    /// permissions are set.
    /// On failure, leaves nothing behind that it created.
    fn copy_preserving(&self, from: &Path, to: &Path) -> io::Result<Copied>;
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
