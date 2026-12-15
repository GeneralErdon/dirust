#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::time::{Duration, SystemTime};

use dirust_core::fsops::{EntryKind, FileSystem, RealFs};

fn write(path: &Path, content: &str) {
    fs::write(path, content).unwrap();
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap()
}

#[test]
fn noreplace_refuses_existing_target() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (dir.path().join("a"), dir.path().join("b"));
    write(&a, "A");
    write(&b, "B");
    let err = RealFs.rename_noreplace(&a, &b).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::AlreadyExists);
    assert_eq!(read(&b), "B");
    assert_eq!(read(&a), "A");
}

#[test]
fn noreplace_moves_to_free_target() {
    let dir = tempfile::tempdir().unwrap();
    let (a, c) = (dir.path().join("a"), dir.path().join("c"));
    write(&a, "A");
    RealFs.rename_noreplace(&a, &c).unwrap();
    assert_eq!(read(&c), "A");
    assert!(!a.exists());
}

#[test]
fn noreplace_is_case_insensitive_aware() {
    let dir = tempfile::tempdir().unwrap();
    write(&dir.path().join("Probe"), "");
    if !dir.path().join("probe").exists() {
        return; // case-sensitive volume: nothing to check here
    }
    let (existing, x) = (dir.path().join("report.pdf"), dir.path().join("x"));
    write(&existing, "original");
    write(&x, "new");
    let err = RealFs
        .rename_noreplace(&x, &dir.path().join("Report.pdf"))
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::AlreadyExists);
    assert_eq!(read(&existing), "original");
    assert_eq!(read(&x), "new");
}

#[cfg(unix)]
#[test]
fn entry_does_not_follow_symlinks() {
    let dir = tempfile::tempdir().unwrap();
    let (a, l) = (dir.path().join("a"), dir.path().join("l"));
    write(&a, "A");
    std::os::unix::fs::symlink(&a, &l).unwrap();
    assert_eq!(RealFs.entry(&l).unwrap().0, EntryKind::Symlink);
    assert_eq!(RealFs.entry(&a).unwrap().0, EntryKind::File);
    assert_eq!(RealFs.entry(dir.path()).unwrap().0, EntryKind::Dir);
    assert!(RealFs.exists_no_follow(&l).unwrap());
    fs::remove_file(&a).unwrap();
    assert!(
        RealFs.exists_no_follow(&l).unwrap(),
        "dangling link still exists"
    );
    assert!(!RealFs.exists_no_follow(&a).unwrap());
}

#[test]
fn copy_preserving_keeps_content_and_mtime_and_never_overwrites() {
    let dir = tempfile::tempdir().unwrap();
    let (src, dst) = (dir.path().join("src"), dir.path().join("dst"));
    write(&src, "payload");
    let past = SystemTime::UNIX_EPOCH + Duration::from_secs(1_500_000_000);
    fs::File::options()
        .write(true)
        .open(&src)
        .unwrap()
        .set_modified(past)
        .unwrap();

    RealFs.copy_preserving(&src, &dst).unwrap();
    assert_eq!(read(&dst), "payload");
    let (kind, s1) = RealFs.entry(&src).unwrap();
    let (_, s2) = RealFs.entry(&dst).unwrap();
    assert_eq!(kind, EntryKind::File);
    assert_eq!(s1, s2);

    let other = dir.path().join("other");
    write(&other, "keep me");
    let err = RealFs.copy_preserving(&src, &other).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::AlreadyExists);
    assert_eq!(read(&other), "keep me");
}

#[test]
fn remove_empty_dir_refuses_non_empty() {
    let dir = tempfile::tempdir().unwrap();
    let sub = dir.path().join("sub");
    fs::create_dir(&sub).unwrap();
    write(&sub.join("f"), "x");
    assert!(RealFs.remove_empty_dir(&sub).is_err());
    assert_eq!(read(&sub.join("f")), "x");
    fs::remove_file(sub.join("f")).unwrap();
    RealFs.remove_empty_dir(&sub).unwrap();
    assert!(!sub.exists());
}

#[test]
fn create_dir_is_single_level_and_reports_existing() {
    let dir = tempfile::tempdir().unwrap();
    let sub = dir.path().join("sub");
    RealFs.create_dir(&sub).unwrap();
    assert_eq!(
        RealFs.create_dir(&sub).unwrap_err().kind(),
        ErrorKind::AlreadyExists
    );
    assert!(RealFs.create_dir(&dir.path().join("x/y")).is_err());
    RealFs.sync_dir(dir.path()).unwrap();
}

#[cfg(all(unix, feature = "test-util"))]
#[test]
fn link_then_unlink_refuses_existing_target() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (dir.path().join("a"), dir.path().join("b"));
    write(&a, "A");
    write(&b, "B");
    let err = dirust_core::fsops::link_then_unlink(&a, &b).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::AlreadyExists);
    assert_eq!(read(&a), "A");
    assert_eq!(read(&b), "B");
}

#[cfg(all(unix, feature = "test-util"))]
#[test]
fn link_then_unlink_moves_file() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (dir.path().join("a"), dir.path().join("b"));
    write(&a, "A");
    dirust_core::fsops::link_then_unlink(&a, &b).unwrap();
    assert!(!a.exists());
    assert_eq!(read(&b), "A");
}

#[cfg(windows)]
#[test]
fn long_paths_work() {
    let dir = tempfile::tempdir().unwrap();
    let mut deep = dir.path().to_path_buf();
    while deep.as_os_str().len() < 300 {
        deep.push("a_fairly_long_directory_name_for_testing");
        RealFs.create_dir(&deep).unwrap();
    }
    let (a, b) = (deep.join("a.txt"), deep.join("b.txt"));
    fs::write(&a, "A").unwrap(); // std handles long paths itself
    RealFs.rename_noreplace(&a, &b).unwrap();
    assert!(RealFs.exists_no_follow(&b).unwrap());
    assert!(!RealFs.exists_no_follow(&a).unwrap());
}

#[test]
fn hash_matches_blake3() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("blob");
    let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
    let bytes: Vec<u8> = (0..200 * 1024)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state.to_le_bytes()[0]
        })
        .collect();
    fs::write(&path, &bytes).unwrap();
    assert_eq!(RealFs.hash_file(&path).unwrap(), blake3::hash(&bytes));
}

#[test]
fn canonicalize_returns_plain_absolute_paths() {
    let dir = tempfile::tempdir().unwrap();
    let canonical = RealFs.canonicalize(dir.path()).unwrap();
    assert!(canonical.is_absolute());
    assert!(
        !canonical.to_string_lossy().starts_with(r"\\?\"),
        "{}",
        canonical.display()
    );
}

#[test]
fn is_prefix_of_compares_bytes() {
    let d = tempfile::tempdir().unwrap();
    let full = d.path().join("full");
    let big: String = "0123456789".repeat(2000); // spans several buffer fills
    write(&full, &big);
    let cases = [
        ("", true),
        ("0123", true),
        (big.as_str(), true),
        ("0124", false),
        (&*format!("{big}x"), false),
    ];
    for (i, (content, expected)) in cases.iter().enumerate() {
        let part = d.path().join(format!("part{i}"));
        write(&part, content);
        assert_eq!(
            RealFs.is_prefix_of(&part, &full).unwrap(),
            *expected,
            "case {i}"
        );
    }
}
