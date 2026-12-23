//! The real filesystem.

use std::fs;
use std::io::{self, BufRead, Read};
use std::path::{Path, PathBuf};

use super::{Copied, EntryKind, FileIdentity, FileSystem, attrs, noreplace};
use crate::plan::FileStamp;

/// [`FileSystem`] backed by `std::fs` and the per-OS no-replace rename.
#[derive(Debug, Clone, Copy, Default)]
pub struct RealFs;

impl FileSystem for RealFs {
    fn entry(&self, path: &Path) -> io::Result<(EntryKind, FileStamp)> {
        let meta = fs::symlink_metadata(path)?;
        let ft = meta.file_type();
        let kind = if ft.is_symlink() {
            EntryKind::Symlink
        } else if ft.is_file() {
            EntryKind::File
        } else if ft.is_dir() {
            EntryKind::Dir
        } else {
            EntryKind::Other
        };
        Ok((kind, FileStamp::from_metadata(&meta)?))
    }

    fn identity(&self, path: &Path) -> io::Result<FileIdentity> {
        let meta = fs::symlink_metadata(path)?;
        #[cfg(unix)]
        let inode = {
            use std::os::unix::fs::MetadataExt;
            Some((meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()))
        };
        #[cfg(not(unix))]
        let inode = None;
        Ok(FileIdentity {
            stamp: FileStamp::from_metadata(&meta)?,
            inode,
        })
    }

    fn exists_no_follow(&self, path: &Path) -> io::Result<bool> {
        match fs::symlink_metadata(path) {
            Ok(_) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }

    fn create_dir(&self, path: &Path) -> io::Result<()> {
        fs::create_dir(path)
    }

    #[cfg(unix)]
    fn dir_mode(&self, path: &Path) -> io::Result<Option<u32>> {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::symlink_metadata(path)?.permissions().mode();
        Ok(Some(mode & 0o7777))
    }

    #[cfg(not(unix))]
    fn dir_mode(&self, _path: &Path) -> io::Result<Option<u32>> {
        Ok(None)
    }

    #[cfg(unix)]
    fn create_dir_with_mode(&self, path: &Path, mode: u32) -> io::Result<()> {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        fs::DirBuilder::new().mode(mode).create(path)?;
        // The umask may have taken bits away.
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).inspect_err(|_| {
            let _ = fs::remove_dir(path);
        })
    }

    #[cfg(not(unix))]
    fn create_dir_with_mode(&self, path: &Path, _mode: u32) -> io::Result<()> {
        fs::create_dir(path)
    }

    fn rename_noreplace(&self, from: &Path, to: &Path) -> io::Result<()> {
        noreplace::rename_noreplace(from, to)
    }

    fn copy_preserving(&self, from: &Path, to: &Path) -> io::Result<Copied> {
        let mut src = fs::File::open(from)?;
        let meta = src.metadata()?;
        let mut options = fs::File::options();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut dst = options.open(to)?;
        let result = (|| {
            io::copy(&mut src, &mut dst)?;
            // Before the permissions: a read-only file refuses attributes.
            let kept = attrs::copy_attributes(&src, &dst);
            dst.set_permissions(meta.permissions())?;
            dst.set_modified(meta.modified()?)?;
            dst.sync_all()?;
            Ok(Copied {
                attributes_lost: !kept,
            })
        })();
        if result.is_err() {
            drop(dst);
            // Best effort: never leave a partial copy behind.
            let _ = fs::remove_file(to);
        }
        result
    }

    fn hash_file(&self, path: &Path) -> io::Result<blake3::Hash> {
        let mut hasher = blake3::Hasher::new();
        hasher.update_reader(fs::File::open(path)?)?;
        Ok(hasher.finalize())
    }

    fn is_prefix_of(&self, part: &Path, full: &Path) -> io::Result<bool> {
        let mut part = io::BufReader::new(fs::File::open(part)?);
        let mut full = io::BufReader::new(fs::File::open(full)?);
        let mut theirs = Vec::new();
        loop {
            let chunk = part.fill_buf()?;
            if chunk.is_empty() {
                return Ok(true);
            }
            let n = chunk.len();
            theirs.resize(n, 0);
            if full.read_exact(&mut theirs).is_err() || theirs != chunk {
                return Ok(false);
            }
            part.consume(n);
        }
    }

    fn remove_file(&self, path: &Path) -> io::Result<()> {
        fs::remove_file(path)
    }

    fn remove_empty_dir(&self, path: &Path) -> io::Result<()> {
        fs::remove_dir(path)
    }

    #[cfg(unix)]
    fn sync_dir(&self, path: &Path) -> io::Result<()> {
        fs::File::open(path)?.sync_all()
    }

    /// MOVEFILE_WRITE_THROUGH only flushes moves done as copy+delete, not a
    /// rename within a volume, so flush the directory itself: a directory
    /// handle needs FILE_FLAG_BACKUP_SEMANTICS, and write access for
    /// FlushFileBuffers (what `sync_all` calls).
    #[cfg(windows)]
    fn sync_dir(&self, path: &Path) -> io::Result<()> {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        fs::File::options()
            .write(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)?
            .sync_all()
    }

    #[cfg(not(any(unix, windows)))]
    fn sync_dir(&self, _path: &Path) -> io::Result<()> {
        Ok(())
    }

    fn canonicalize(&self, path: &Path) -> io::Result<PathBuf> {
        fs::canonicalize(path).map(strip_verbatim_disk)
    }
}

/// `\\?\C:\x` → `C:\x`, so canonical paths compare equal to user-typed ones.
#[cfg(windows)]
fn strip_verbatim_disk(path: PathBuf) -> PathBuf {
    use std::path::{Component, Prefix};
    let mut components = path.components();
    if let Some(Component::Prefix(prefix)) = components.next()
        && let Prefix::VerbatimDisk(letter) = prefix.kind()
    {
        let mut plain = PathBuf::from(format!("{}:\\", char::from(letter)));
        plain.extend(components.filter(|c| !matches!(c, Component::RootDir)));
        return plain;
    }
    path
}

#[cfg(not(windows))]
fn strip_verbatim_disk(path: PathBuf) -> PathBuf {
    path
}
