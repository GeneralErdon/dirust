#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Auditor, whole-product pass: a cross-device move must not remove a source
//! that changed after it was copied.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

mod common;

use common::World;
use dirust_core::execute::{ActionOutcome, ApplyReport, SkipReason};
use dirust_core::fsops::{Copied, EntryKind, FileIdentity, FileSystem, RealFs};
use dirust_core::plan::{Action, FileStamp, Plan};
use dirust_core::progress::{CancelToken, NoProgress};

/// What another program does to the source while its copy is verified.
#[derive(Clone, Copy)]
enum Edit {
    Append,
    Replace,
    /// Same size and date: only the file itself differs.
    ReplaceSameStamp,
    /// Gone, as when another program moves it away.
    Remove,
}

/// The root and the destination are on different disks, and `source` is
/// edited right after its copy was hashed.
struct EditedWhileVerifying {
    source: PathBuf,
    edit: Edit,
}

fn is_temp(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|n| n.to_string_lossy().starts_with(".dirust-tmp-"))
}

impl FileSystem for EditedWhileVerifying {
    fn entry(&self, path: &Path) -> io::Result<(EntryKind, FileStamp)> {
        RealFs.entry(path)
    }
    fn identity(&self, path: &Path) -> io::Result<FileIdentity> {
        RealFs.identity(path)
    }
    fn dir_mode(&self, path: &Path) -> io::Result<Option<u32>> {
        RealFs.dir_mode(path)
    }
    fn create_dir_with_mode(&self, path: &Path, mode: u32) -> io::Result<()> {
        RealFs.create_dir_with_mode(path, mode)
    }
    fn exists_no_follow(&self, path: &Path) -> io::Result<bool> {
        RealFs.exists_no_follow(path)
    }
    fn create_dir(&self, path: &Path) -> io::Result<()> {
        RealFs.create_dir(path)
    }
    fn rename_noreplace(&self, from: &Path, to: &Path) -> io::Result<()> {
        if from == self.source {
            return Err(io::ErrorKind::CrossesDevices.into());
        }
        RealFs.rename_noreplace(from, to)
    }
    fn copy_preserving(&self, from: &Path, to: &Path) -> io::Result<Copied> {
        RealFs.copy_preserving(from, to)
    }
    fn hash_file(&self, path: &Path) -> io::Result<blake3::Hash> {
        let hash = RealFs.hash_file(path)?;
        if is_temp(path) {
            match self.edit {
                Edit::Append => fs::File::options()
                    .append(true)
                    .open(&self.source)?
                    .write_all(b" + new work")?,
                Edit::Replace => {
                    let saved = self.source.with_extension("saving");
                    fs::write(&saved, b"new work")?;
                    fs::rename(&saved, &self.source)?;
                }
                Edit::ReplaceSameStamp => {
                    let saved = self.source.with_extension("saving");
                    fs::write(&saved, b"ALPHA")?;
                    let when = fs::metadata(&self.source)?.modified()?;
                    fs::File::options()
                        .write(true)
                        .open(&saved)?
                        .set_modified(when)?;
                    fs::rename(&saved, &self.source)?;
                }
                Edit::Remove => fs::remove_file(&self.source)?,
            }
        }
        Ok(hash)
    }
    fn is_prefix_of(&self, part: &Path, full: &Path) -> io::Result<bool> {
        RealFs.is_prefix_of(part, full)
    }
    fn remove_file(&self, path: &Path) -> io::Result<()> {
        RealFs.remove_file(path)
    }
    fn remove_empty_dir(&self, path: &Path) -> io::Result<()> {
        RealFs.remove_empty_dir(path)
    }
    fn sync_dir(&self, path: &Path) -> io::Result<()> {
        RealFs.sync_dir(path)
    }
    fn canonicalize(&self, path: &Path) -> io::Result<PathBuf> {
        RealFs.canonicalize(path)
    }
}

/// Every regular file below `dir`, as text.
fn contents(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            out.extend(contents(&path));
        } else {
            out.push(fs::read_to_string(&path).unwrap());
        }
    }
    out
}

fn edited_move(w: &World, edit: Edit) -> ApplyReport {
    let source = w.root.join("a.txt");
    let plan = Plan {
        actions: w
            .plan()
            .actions
            .into_iter()
            .filter(|a| match a {
                Action::Move { from, .. } => *from == source,
                _ => true,
            })
            .collect(),
        ..w.plan()
    };
    let fs = EditedWhileVerifying { source, edit };
    let mut session = w.session(&RealFs);
    w.run_with(
        &fs,
        &mut session,
        &plan,
        &NoProgress,
        &CancelToken::default(),
    )
    .unwrap()
}

fn new_work_survives(edit: Edit, new: &str) {
    let w = World::new();
    let report = edited_move(&w, edit);
    assert!(
        contents(&w.root).iter().any(|c| c.ends_with(new)),
        "the edit is gone; the report says {:?}",
        report.outcomes
    );
    assert_eq!(
        report.outcomes[1],
        ActionOutcome::Skipped {
            seq: 1,
            reason: SkipReason::SourceChanged
        }
    );
    // The outdated copy is not left behind.
    assert!(contents(&w.sorted).is_empty());
}

#[test]
fn cross_device_move_keeps_a_source_appended_to_during_verification() {
    new_work_survives(Edit::Append, "new work");
}

#[test]
fn cross_device_move_keeps_a_source_replaced_during_verification() {
    new_work_survives(Edit::Replace, "new work");
}

/// Only Unix tells such files apart.
#[cfg(unix)]
#[test]
fn cross_device_move_keeps_a_replacement_with_the_same_size_and_date() {
    new_work_survives(Edit::ReplaceSameStamp, "ALPHA");
}

#[test]
fn cross_device_move_keeps_the_copy_when_the_source_vanishes() {
    let w = World::new();
    let report = edited_move(&w, Edit::Remove);
    assert_eq!(report.outcomes[1], ActionOutcome::Done { seq: 1 });
    assert_eq!(contents(&w.sorted), ["alpha"]);
}

/// The copy of a private file is private from its first byte: a FIFO as the
/// source keeps the copy unfinished while its permissions are checked.
#[cfg(target_os = "linux")]
#[test]
fn an_unfinished_copy_is_readable_only_by_its_owner() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let (fifo, copy) = (dir.path().join("fifo"), dir.path().join("copy"));
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    let copying = std::thread::spawn({
        let (fifo, copy) = (fifo.clone(), copy.clone());
        move || RealFs.copy_preserving(&fifo, &copy)
    });
    let mut writer = fs::File::options().write(true).open(&fifo).unwrap();
    writer.write_all(b"secret").unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !copy.exists() {
        assert!(std::time::Instant::now() < deadline, "the copy never began");
        std::thread::yield_now();
    }
    let mode = fs::metadata(&copy).unwrap().permissions().mode() & 0o777;
    drop(writer);
    copying.join().unwrap().unwrap();
    assert_eq!(format!("{mode:o}"), "600");
}

/// Tags survive a copy, on a read-only file too.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn a_copy_keeps_extended_attributes() {
    use rustix::fs::{XattrFlags, getxattr, setxattr};
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let (from, to) = (dir.path().join("a"), dir.path().join("b"));
    fs::write(&from, b"x").unwrap();
    if setxattr(&from, "user.note", b"holiday", XattrFlags::empty()).is_err() {
        return; // This temp folder stores no attributes.
    }
    setxattr(&from, "user.empty", b"", XattrFlags::empty()).unwrap();
    fs::set_permissions(&from, fs::Permissions::from_mode(0o444)).unwrap();

    let copied = RealFs.copy_preserving(&from, &to).unwrap();

    assert!(!copied.attributes_lost);
    let mut buf = [0u8; 32];
    let n = getxattr(&to, "user.note", &mut buf).unwrap();
    assert_eq!(&buf[..n], b"holiday");
    assert_eq!(getxattr(&to, "user.empty", &mut buf).unwrap(), 0);
}
