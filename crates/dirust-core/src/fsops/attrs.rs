//! Extended attributes (tags, comments, ACLs) of a file copied across devices.

use std::fs::File;

/// Copy the attributes that belong to the user from `from` to `to`. Returns
/// whether all of them were kept: some filesystems (FAT, many network ones)
/// store none, and that must be told, not hidden.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) fn copy_attributes(from: &File, to: &File) -> bool {
    use rustix::fs::{XattrFlags, fsetxattr};
    use rustix::io::Errno;

    let names = match read_sized(
        || rustix::fs::flistxattr_query(from),
        |buf| rustix::fs::flistxattr(from, buf),
    ) {
        Ok(names) => names,
        Err(Errno::NOTSUP) => return true,
        Err(_) => return false,
    };
    let mut kept = true;
    for name in names.split(|b| *b == 0).filter(|n| belongs_to_user(n)) {
        kept &= read_sized(
            || rustix::fs::fgetxattr_query(from, name),
            |buf| rustix::fs::fgetxattr(from, name, buf),
        )
        .and_then(|value| fsetxattr(to, name, &value, XattrFlags::empty()))
        .is_ok();
    }
    kept
}

/// Not supported here: alternate data streams on Windows stay behind.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(super) fn copy_attributes(_from: &File, _to: &File) -> bool {
    true
}

/// Labels and properties the system sets by itself (SELinux, btrfs…) are for
/// the destination to decide.
#[cfg(target_os = "linux")]
fn belongs_to_user(name: &[u8]) -> bool {
    name.starts_with(b"user.")
        || name == b"system.posix_acl_access"
        || name == b"security.capability"
}

/// macOS manages these itself and refuses to set them.
#[cfg(target_os = "macos")]
fn belongs_to_user(name: &[u8]) -> bool {
    !name.is_empty()
        && ![
            &b"com.apple.provenance"[..],
            b"com.apple.macl",
            b"com.apple.rootless",
        ]
        .contains(&name)
}

/// Ask for the size, then read; again if it grew in between.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn read_sized(
    size: impl Fn() -> rustix::io::Result<usize>,
    read: impl Fn(&mut [u8]) -> rustix::io::Result<usize>,
) -> rustix::io::Result<Vec<u8>> {
    use rustix::io::Errno;
    for _ in 0..4 {
        let len = size()?;
        if len == 0 {
            return Ok(Vec::new());
        }
        let mut buf = vec![0; len];
        match read(&mut buf) {
            Ok(n) => {
                buf.truncate(n);
                return Ok(buf);
            }
            Err(Errno::RANGE) => {}
            Err(e) => return Err(e),
        }
    }
    Err(Errno::RANGE)
}
