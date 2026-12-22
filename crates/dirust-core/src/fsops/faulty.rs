//! A [`FileSystem`] wrapper that injects faults and records calls (tests only).

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use super::{Copied, EntryKind, FileIdentity, FileSystem};
use crate::plan::FileStamp;

/// Which trait method a fault or a recorded call refers to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FsOp {
    /// `entry`, `identity`, `dir_mode` and `exists_no_follow`.
    Entry,
    /// `create_dir` and `create_dir_with_mode`.
    CreateDir,
    /// `rename_noreplace`.
    Rename,
    /// `copy_preserving`.
    Copy,
    /// `hash_file` and `is_prefix_of`.
    Hash,
    /// `remove_file`.
    RemoveFile,
    /// `remove_empty_dir`.
    RemoveDir,
    /// `sync_dir`.
    SyncDir,
    /// `canonicalize`.
    Canonicalize,
}

/// A fault to inject. Faults stay active until the `FaultyFs` is dropped.
#[derive(Debug, Clone)]
pub enum Fault {
    /// Renaming exactly `from` reports `CrossesDevices`.
    RenameCrossesDevices {
        /// Source path that triggers the fault.
        from: PathBuf,
    },
    /// Every rename reports `Unsupported`.
    RenameUnsupported,
    /// Every copy flips one byte of the destination after copying.
    CorruptCopy,
    /// `op` on exactly `path` (either argument for two-path ops) fails with `kind`.
    FailOp {
        /// Operation to fail.
        op: FsOp,
        /// Path that triggers the fault.
        path: PathBuf,
        /// Error kind returned.
        kind: io::ErrorKind,
    },
}

/// Fault-injecting wrapper around another [`FileSystem`].
#[derive(Debug)]
pub struct FaultyFs<F: FileSystem> {
    inner: F,
    faults: Mutex<Vec<Fault>>,
    calls: Mutex<Vec<(FsOp, PathBuf)>>,
}

impl<F: FileSystem> FaultyFs<F> {
    /// Wrap `inner` with no faults.
    pub fn new(inner: F) -> Self {
        FaultyFs {
            inner,
            faults: Mutex::new(Vec::new()),
            calls: Mutex::new(Vec::new()),
        }
    }

    /// Add a fault.
    pub fn inject(&self, fault: Fault) {
        self.faults
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(fault);
    }

    /// Every call made so far, in order, with its first path argument.
    pub fn calls(&self) -> Vec<(FsOp, PathBuf)> {
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn record(&self, op: FsOp, path: &Path) {
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((op, path.to_path_buf()));
    }

    fn check(&self, op: FsOp, paths: &[&Path]) -> io::Result<()> {
        if let Some(first) = paths.first() {
            self.record(op, first);
        }
        let faults = self.faults.lock().unwrap_or_else(PoisonError::into_inner);
        for fault in faults.iter() {
            match fault {
                Fault::FailOp {
                    op: fop,
                    path,
                    kind,
                } if *fop == op && paths.contains(&path.as_path()) => {
                    return Err(io::Error::new(*kind, "injected fault"));
                }
                Fault::RenameCrossesDevices { from }
                    if op == FsOp::Rename && paths.first() == Some(&from.as_path()) =>
                {
                    return Err(io::Error::new(
                        io::ErrorKind::CrossesDevices,
                        "injected cross-device",
                    ));
                }
                Fault::RenameUnsupported if op == FsOp::Rename => {
                    return Err(io::Error::new(
                        io::ErrorKind::Unsupported,
                        "injected unsupported rename",
                    ));
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn corrupt_copies(&self) -> bool {
        self.faults
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .any(|f| matches!(f, Fault::CorruptCopy))
    }
}

impl<F: FileSystem> FileSystem for FaultyFs<F> {
    fn entry(&self, path: &Path) -> io::Result<(EntryKind, FileStamp)> {
        self.check(FsOp::Entry, &[path])?;
        self.inner.entry(path)
    }

    fn identity(&self, path: &Path) -> io::Result<FileIdentity> {
        self.check(FsOp::Entry, &[path])?;
        self.inner.identity(path)
    }

    fn dir_mode(&self, path: &Path) -> io::Result<Option<u32>> {
        self.check(FsOp::Entry, &[path])?;
        self.inner.dir_mode(path)
    }

    fn create_dir_with_mode(&self, path: &Path, mode: u32) -> io::Result<()> {
        self.check(FsOp::CreateDir, &[path])?;
        self.inner.create_dir_with_mode(path, mode)
    }

    fn exists_no_follow(&self, path: &Path) -> io::Result<bool> {
        self.check(FsOp::Entry, &[path])?;
        self.inner.exists_no_follow(path)
    }

    fn create_dir(&self, path: &Path) -> io::Result<()> {
        self.check(FsOp::CreateDir, &[path])?;
        self.inner.create_dir(path)
    }

    fn rename_noreplace(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.check(FsOp::Rename, &[from, to])?;
        self.inner.rename_noreplace(from, to)
    }

    fn copy_preserving(&self, from: &Path, to: &Path) -> io::Result<Copied> {
        self.check(FsOp::Copy, &[from, to])?;
        let copied = self.inner.copy_preserving(from, to)?;
        if self.corrupt_copies() {
            let mut bytes = std::fs::read(to)?;
            match bytes.first_mut() {
                Some(b) => *b ^= 0xff,
                None => bytes.push(0),
            }
            std::fs::write(to, bytes)?;
        }
        Ok(copied)
    }

    fn hash_file(&self, path: &Path) -> io::Result<blake3::Hash> {
        self.check(FsOp::Hash, &[path])?;
        self.inner.hash_file(path)
    }

    fn is_prefix_of(&self, part: &Path, full: &Path) -> io::Result<bool> {
        self.check(FsOp::Hash, &[part, full])?;
        self.inner.is_prefix_of(part, full)
    }

    fn remove_file(&self, path: &Path) -> io::Result<()> {
        self.check(FsOp::RemoveFile, &[path])?;
        self.inner.remove_file(path)
    }

    fn remove_empty_dir(&self, path: &Path) -> io::Result<()> {
        self.check(FsOp::RemoveDir, &[path])?;
        self.inner.remove_empty_dir(path)
    }

    fn sync_dir(&self, path: &Path) -> io::Result<()> {
        self.check(FsOp::SyncDir, &[path])?;
        self.inner.sync_dir(path)
    }

    fn canonicalize(&self, path: &Path) -> io::Result<PathBuf> {
        self.check(FsOp::Canonicalize, &[path])?;
        self.inner.canonicalize(path)
    }
}
