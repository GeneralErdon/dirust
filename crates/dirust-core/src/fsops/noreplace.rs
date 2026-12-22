//! Atomic rename that never replaces an existing entry.
//!
//! With `disk`, the only module allowed to use `unsafe` (FFI), one `// SAFETY:` per block.

use std::io;
use std::path::Path;

/// Linux: `renameat2(RENAME_NOREPLACE)`, falling back to link + unlink where
/// the filesystem doesn't support it.
#[cfg(target_os = "linux")]
pub(crate) fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    use rustix::io::Errno;
    match renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE) {
        Ok(()) => Ok(()),
        Err(e)
            if e == Errno::INVAL
                || e == Errno::NOSYS
                || e == Errno::NOTSUP
                || e == Errno::OPNOTSUPP =>
        {
            link_then_unlink(from, to)
        }
        Err(e) => Err(io::Error::from(e)),
    }
}

/// macOS: `renamex_np(RENAME_EXCL)`, falling back to link + unlink.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
pub(crate) fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let from_c = CString::new(from.as_os_str().as_bytes())?;
    let to_c = CString::new(to.as_os_str().as_bytes())?;
    // SAFETY: both pointers come from live, NUL-terminated CStrings owned by this
    // frame; renamex_np only reads them and does not retain them.
    let rc = unsafe { libc::renamex_np(from_c.as_ptr(), to_c.as_ptr(), libc::RENAME_EXCL) };
    if rc == 0 {
        return Ok(());
    }
    let err = io::Error::last_os_error();
    match err.raw_os_error() {
        Some(code) if code == libc::ENOTSUP || code == libc::EINVAL => link_then_unlink(from, to),
        _ => Err(err),
    }
}

/// Other Unixes: link + unlink only.
#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
pub(crate) fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    link_then_unlink(from, to)
}

/// Windows: `MoveFileExW` with `MOVEFILE_WRITE_THROUGH` and without
/// `MOVEFILE_REPLACE_EXISTING`/`MOVEFILE_COPY_ALLOWED`, on `\\?\` paths.
#[cfg(windows)]
#[allow(unsafe_code)]
pub(crate) fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::{MOVEFILE_WRITE_THROUGH, MoveFileExW};
    let from_w = verbatim_wide(from)?;
    let to_w = verbatim_wide(to)?;
    // SAFETY: both buffers are NUL-terminated UTF-16 owned by this frame and
    // outlive the call; MoveFileExW only reads them.
    let ok = unsafe { MoveFileExW(from_w.as_ptr(), to_w.as_ptr(), MOVEFILE_WRITE_THROUGH) };
    if ok != 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Absolute, backslash-separated, `\\?\`-prefixed, NUL-terminated UTF-16.
#[cfg(windows)]
pub(super) fn verbatim_wide(path: &Path) -> io::Result<Vec<u16>> {
    use std::os::windows::ffi::OsStrExt;
    let absolute = std::path::absolute(path)?;
    let wide: Vec<u16> = absolute
        .as_os_str()
        .encode_wide()
        .map(|c| {
            if c == u16::from(b'/') {
                u16::from(b'\\')
            } else {
                c
            }
        })
        .collect();
    let bs = u16::from(b'\\');
    let starts = |prefix: &str| {
        let p: Vec<u16> = prefix.encode_utf16().collect();
        wide.starts_with(&p)
    };
    let mut out: Vec<u16> = Vec::with_capacity(wide.len() + 8);
    if starts(r"\\?\") || starts(r"\\.\") {
        out.extend_from_slice(&wide);
    } else if wide.len() >= 2 && wide[0] == bs && wide[1] == bs {
        out.extend(r"\\?\UNC\".encode_utf16());
        out.extend_from_slice(&wide[2..]);
    } else {
        out.extend(r"\\?\".encode_utf16());
        out.extend_from_slice(&wide);
    }
    if out.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "path contains a NUL character",
        ));
    }
    out.push(0);
    Ok(out)
}

/// Fallback: hard-link `to` (fails atomically if it exists), then unlink `from`.
///
/// If the unlink fails, the new link is removed only after confirming it is
/// the same file (device + inode); otherwise both are left and the error returned.
#[cfg(unix)]
pub fn link_then_unlink(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    if let Err(e) = std::fs::hard_link(from, to) {
        let unsupported = matches!(e.raw_os_error(), Some(code) if is_unsupported_link_errno(code));
        return Err(if unsupported {
            io::Error::new(
                io::ErrorKind::Unsupported,
                "no-replace rename is not supported on this filesystem",
            )
        } else {
            e
        });
    }
    if let Err(unlink_err) = std::fs::remove_file(from) {
        let same = match (
            std::fs::symlink_metadata(from),
            std::fs::symlink_metadata(to),
        ) {
            (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
            _ => false,
        };
        if same {
            let _ = std::fs::remove_file(to);
        }
        return Err(unlink_err);
    }
    Ok(())
}

/// Errors from `link(2)` meaning "this filesystem can't do hard links".
#[cfg(target_os = "linux")]
fn is_unsupported_link_errno(code: i32) -> bool {
    use rustix::io::Errno;
    let e = Errno::from_raw_os_error(code);
    e == Errno::PERM || e == Errno::NOSYS || e == Errno::OPNOTSUPP
}

/// Errors from `link(2)` meaning "this filesystem can't do hard links".
#[cfg(target_os = "macos")]
fn is_unsupported_link_errno(code: i32) -> bool {
    code == libc::EPERM || code == libc::ENOTSUP || code == libc::ENOSYS
}

/// Errors from `link(2)` meaning "this filesystem can't do hard links".
#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
fn is_unsupported_link_errno(code: i32) -> bool {
    const EPERM: i32 = 1; // same value on every Unix
    code == EPERM
}
