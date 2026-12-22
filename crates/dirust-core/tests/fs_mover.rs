#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use dirust_core::fsops::faulty::{Fault, FaultyFs, FsOp};
use dirust_core::fsops::mover::{MoveError, MoveOutcome, move_file};
use dirust_core::fsops::{FileSystem, RealFs};
use dirust_core::plan::{TEMP_PREFIX, temp_name_for};

struct Tree {
    _dir: tempfile::TempDir,
    from: PathBuf,
    to: PathBuf,
}

fn tree() -> Tree {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    let dst = dir.path().join("dst");
    fs::create_dir(&src).unwrap();
    fs::create_dir(&dst).unwrap();
    let from = src.join("photo.jpg");
    fs::write(&from, b"original bytes").unwrap();
    let past = SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000);
    fs::File::options()
        .write(true)
        .open(&from)
        .unwrap()
        .set_modified(past)
        .unwrap();
    Tree {
        from,
        to: dst.join("photo.jpg"),
        _dir: dir,
    }
}

fn no_temp_left(dir: &Path) -> bool {
    fs::read_dir(dir).unwrap().all(|e| {
        !e.unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(TEMP_PREFIX)
    })
}

fn tmp_name() -> std::ffi::OsString {
    temp_name_for(7, 3)
}

#[test]
fn same_device_move_renames() {
    let t = tree();
    let out = move_file(&RealFs, &t.from, &t.to, &tmp_name()).unwrap();
    assert!(matches!(out, MoveOutcome::Renamed));
    assert_eq!(fs::read(&t.to).unwrap(), b"original bytes");
    assert!(!t.from.exists());
}

#[test]
fn cross_device_move_copies_verifies_and_preserves_mtime() {
    let t = tree();
    let before = RealFs.entry(&t.from).unwrap().1;
    let fs_ = FaultyFs::new(RealFs);
    fs_.inject(Fault::RenameCrossesDevices {
        from: t.from.clone(),
    });
    let out = move_file(&fs_, &t.from, &t.to, &tmp_name()).unwrap();
    assert!(matches!(out, MoveOutcome::CopiedAcrossDevices(_)));
    assert_eq!(fs::read(&t.to).unwrap(), b"original bytes");
    assert_eq!(RealFs.entry(&t.to).unwrap().1, before);
    assert!(!t.from.exists());
    assert!(no_temp_left(t.to.parent().unwrap()));
}

#[test]
fn dir_sync_failure_keeps_source() {
    let t = tree();
    let fs_ = FaultyFs::new(RealFs);
    fs_.inject(Fault::RenameCrossesDevices {
        from: t.from.clone(),
    });
    fs_.inject(Fault::FailOp {
        op: FsOp::SyncDir,
        path: t.to.parent().unwrap().to_path_buf(),
        kind: ErrorKind::Other,
    });
    let err = move_file(&fs_, &t.from, &t.to, &tmp_name()).unwrap_err();
    assert!(matches!(err, MoveError::Io(_)), "{err:?}");
    assert_eq!(fs::read(&t.from).unwrap(), b"original bytes");
}

#[test]
fn corrupt_copy_keeps_original() {
    let t = tree();
    let fs_ = FaultyFs::new(RealFs);
    fs_.inject(Fault::RenameCrossesDevices {
        from: t.from.clone(),
    });
    fs_.inject(Fault::CorruptCopy);
    let err = move_file(&fs_, &t.from, &t.to, &tmp_name()).unwrap_err();
    assert!(matches!(err, MoveError::VerifyFailed), "{err:?}");
    assert_eq!(fs::read(&t.from).unwrap(), b"original bytes");
    assert!(!t.to.exists());
    assert!(no_temp_left(t.to.parent().unwrap()));
}

#[test]
fn existing_destination_is_never_replaced() {
    let t = tree();
    fs::write(&t.to, b"already here").unwrap();
    let err = move_file(&RealFs, &t.from, &t.to, &tmp_name()).unwrap_err();
    assert!(matches!(err, MoveError::AlreadyExists), "{err:?}");
    assert_eq!(fs::read(&t.to).unwrap(), b"already here");
    assert_eq!(fs::read(&t.from).unwrap(), b"original bytes");

    let fs_ = FaultyFs::new(RealFs);
    fs_.inject(Fault::RenameCrossesDevices {
        from: t.from.clone(),
    });
    let err = move_file(&fs_, &t.from, &t.to, &tmp_name()).unwrap_err();
    assert!(matches!(err, MoveError::AlreadyExists), "{err:?}");
    assert_eq!(fs::read(&t.to).unwrap(), b"already here");
    assert_eq!(fs::read(&t.from).unwrap(), b"original bytes");
    assert!(no_temp_left(t.to.parent().unwrap()));
}

#[test]
fn remove_failure_after_copy_reports_error_and_keeps_both() {
    let t = tree();
    let fs_ = FaultyFs::new(RealFs);
    fs_.inject(Fault::RenameCrossesDevices {
        from: t.from.clone(),
    });
    fs_.inject(Fault::FailOp {
        op: FsOp::RemoveFile,
        path: t.from.clone(),
        kind: ErrorKind::PermissionDenied,
    });
    let err = move_file(&fs_, &t.from, &t.to, &tmp_name()).unwrap_err();
    assert!(matches!(err, MoveError::Io(_)), "{err:?}");
    assert_eq!(fs::read(&t.to).unwrap(), b"original bytes");
    assert_eq!(fs::read(&t.from).unwrap(), b"original bytes");
    assert!(no_temp_left(t.to.parent().unwrap()));
}

#[test]
fn unsupported_rename_is_an_io_error_and_keeps_source() {
    let t = tree();
    let fs_ = FaultyFs::new(RealFs);
    fs_.inject(Fault::RenameUnsupported);
    let err = move_file(&fs_, &t.from, &t.to, &tmp_name()).unwrap_err();
    assert!(
        matches!(&err, MoveError::Io(e) if e.kind() == ErrorKind::Unsupported),
        "{err:?}"
    );
    assert!(t.from.exists());
    assert!(!t.to.exists());
}

#[test]
fn copy_failure_never_removes_a_file_it_did_not_create() {
    // Final review (Important 1): copy_preserving can fail before creating
    // the temp file; an existing file with that name is not ours.
    let t = tree();
    let squatter = t.to.parent().unwrap().join(tmp_name());
    fs::write(&squatter, b"someone else's").unwrap();
    let faulty = FaultyFs::new(RealFs);
    faulty.inject(Fault::RenameCrossesDevices {
        from: t.from.clone(),
    });
    faulty.inject(Fault::FailOp {
        op: FsOp::Copy,
        path: t.from.clone(),
        kind: ErrorKind::PermissionDenied,
    });
    let err = move_file(&faulty, &t.from, &t.to, &tmp_name()).unwrap_err();
    assert!(matches!(err, MoveError::Io(_)), "{err:?}");
    assert_eq!(fs::read(&squatter).unwrap(), b"someone else's");
    assert!(t.from.exists());
}
