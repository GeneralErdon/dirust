//! What a file really takes on disk, and which file it is.

use std::fs::Metadata;
use std::path::Path;

/// Bytes allocated for the entry `meta` describes (lstat metadata of `path`).
#[cfg(unix)]
pub(crate) fn disk_bytes(_path: &Path, meta: &Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    // `st_blocks` is in units of 512 bytes whatever the block size.
    meta.blocks().saturating_mul(512)
}

/// Bytes allocated for the entry `meta` describes: less than its length for
/// compressed, sparse and cloud-only files.
#[cfg(windows)]
#[allow(unsafe_code)]
pub(crate) fn disk_bytes(path: &Path, meta: &Metadata) -> u64 {
    use windows_sys::Win32::Storage::FileSystem::GetCompressedFileSizeW;
    if !meta.is_file() {
        return meta.len();
    }
    let Ok(wide) = super::noreplace::verbatim_wide(path) else {
        return meta.len();
    };
    let mut high = 0u32;
    // SAFETY: `wide` is NUL-terminated UTF-16 and `high` a valid u32; both
    // outlive the call.
    let low = unsafe { GetCompressedFileSizeW(wide.as_ptr(), &mut high) };
    if low == u32::MAX && std::io::Error::last_os_error().raw_os_error() != Some(0) {
        return meta.len();
    }
    (u64::from(high) << 32) | u64::from(low)
}

/// The filesystem holding the entry, when the platform tells it cheaply.
#[cfg(unix)]
pub(crate) fn device(meta: &Metadata) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    Some(meta.dev())
}

/// The filesystem holding the entry, when the platform tells it cheaply.
#[cfg(windows)]
pub(crate) fn device(_meta: &Metadata) -> Option<u64> {
    None
}

/// Device and inode of a file with several names; `None` for a single name,
/// and on platforms that need the file opened to know.
#[cfg(unix)]
pub(crate) fn shared_id(meta: &Metadata) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    (meta.nlink() > 1).then(|| (meta.dev(), meta.ino()))
}

/// Device and inode of a file with several names; `None` for a single name,
/// and on platforms that need the file opened to know.
#[cfg(windows)]
pub(crate) fn shared_id(_meta: &Metadata) -> Option<(u64, u64)> {
    None
}
