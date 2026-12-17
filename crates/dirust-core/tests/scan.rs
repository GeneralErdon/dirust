#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use common::old_file;
use dirust_core::fsops::{FileSystem, RealFs};
use dirust_core::organize::report::SkipReason;
use dirust_core::organize::scan::{
    ScanOptions, ScanResult, build_exclude, root_project_marker, scan,
};
use dirust_core::paths::{AppDirs, ProtectedPaths};

struct Fixture {
    _dir: tempfile::TempDir,
    base: PathBuf,
    src: PathBuf,
    protected: ProtectedPaths,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let base = RealFs.canonicalize(dir.path()).unwrap();
    let src = base.join("src");
    fs::create_dir(&src).unwrap();
    let protected = ProtectedPaths::new(
        &base.join("home"),
        &AppDirs {
            config_dir: base.join("cfg"),
            data_dir: base.join("data"),
        },
    );
    Fixture {
        _dir: dir,
        base,
        src,
        protected,
    }
}

fn run(f: &Fixture, recursive: bool, include_hidden: bool) -> ScanResult {
    run_with(f, &f.protected, recursive, include_hidden)
}

fn run_with(
    f: &Fixture,
    protected: &ProtectedPaths,
    recursive: bool,
    include_hidden: bool,
) -> ScanResult {
    let exclude = build_exclude(&[".git".to_owned(), "node_modules".to_owned()]).unwrap();
    scan(
        &f.src,
        &ScanOptions {
            recursive,
            include_hidden,
            exclude: &exclude,
            min_age: Duration::from_secs(60),
            now: SystemTime::now(),
            protected,
        },
    )
    .unwrap()
}

fn rel(f: &Fixture, p: &Path) -> String {
    p.strip_prefix(&f.src)
        .unwrap()
        .to_string_lossy()
        .replace('\\', "/")
}

fn files(f: &Fixture, r: &ScanResult) -> Vec<String> {
    r.files.iter().map(|s| rel(f, &s.path)).collect()
}

fn skips(f: &Fixture, r: &ScanResult) -> Vec<(String, SkipReason)> {
    let mut out: Vec<_> = r
        .skipped
        .iter()
        .map(|s| (rel(f, &s.path), s.reason))
        .collect();
    out.sort();
    out
}

#[test]
fn top_level_only_by_default() {
    let f = fixture();
    old_file(&f.src.join("a.jpg"), b"a");
    old_file(&f.src.join("sub/b.jpg"), b"b");
    let r = run(&f, false, false);
    assert_eq!(files(&f, &r), ["a.jpg"]);
    assert_eq!(skips(&f, &r), [("sub".to_owned(), SkipReason::Directory)]);
    assert!(r.dirs.is_empty());
}

#[test]
fn recursive_walks_subfolders_and_counts_entries() {
    let f = fixture();
    old_file(&f.src.join("a.jpg"), b"a");
    old_file(&f.src.join("sub/b.jpg"), b"b");
    old_file(&f.src.join("sub/.hidden"), b"h");
    let r = run(&f, true, false);
    assert_eq!(files(&f, &r), ["a.jpg", "sub/b.jpg"]);
    assert_eq!(r.dirs.len(), 1);
    assert_eq!(rel(&f, &r.dirs[0].path), "sub");
    assert_eq!(r.dirs[0].entries, 2);
    assert!(r.skipped.is_empty(), "{:?}", r.skipped);
}

#[cfg(unix)]
#[test]
fn symlinks_and_specials_are_not_regular() {
    let f = fixture();
    old_file(&f.src.join("real.txt"), b"r");
    std::os::unix::fs::symlink(f.src.join("real.txt"), f.src.join("link.txt")).unwrap();
    let fifo = std::process::Command::new("mkfifo")
        .arg(f.src.join("pipe"))
        .status()
        .is_ok_and(|s| s.success());
    let r = run(&f, false, false);
    assert_eq!(files(&f, &r), ["real.txt"]);
    let s = skips(&f, &r);
    assert!(s.contains(&("link.txt".to_owned(), SkipReason::NotARegularFile)));
    if fifo {
        assert!(s.contains(&("pipe".to_owned(), SkipReason::NotARegularFile)));
    }
}

#[test]
fn protected_subtrees_are_skipped() {
    let f = fixture();
    // dirust's own config dir inside the source is protected.
    let protected = ProtectedPaths::new(
        &f.base.join("home"),
        &AppDirs {
            config_dir: f.src.join("cfg"),
            data_dir: f.base.join("data"),
        },
    );
    old_file(&f.src.join("cfg/config.toml"), b"x");
    old_file(&f.src.join("a.pdf"), b"a");
    let r = run_with(&f, &protected, true, false);
    assert_eq!(files(&f, &r), ["a.pdf"]);
    assert_eq!(skips(&f, &r), [("cfg".to_owned(), SkipReason::OpaqueDir)]);
}

#[test]
fn root_project_marker_finds_markers() {
    let f = fixture();
    assert_eq!(root_project_marker(&f.src).unwrap(), None);
    old_file(&f.src.join("Makefile"), b"all:");
    assert_eq!(
        root_project_marker(&f.src).unwrap().as_deref(),
        Some("Makefile")
    );
    let g = fixture();
    old_file(&g.src.join("App.sln"), b"");
    assert_eq!(
        root_project_marker(&g.src).unwrap().as_deref(),
        Some("App.sln")
    );
}

#[test]
fn hidden_and_excluded_are_silent() {
    let f = fixture();
    old_file(&f.src.join(".x"), b"x");
    old_file(&f.src.join("node_modules/a.js"), b"a");
    old_file(&f.src.join("NODE_MODULES.js"), b"n");
    old_file(&f.src.join(".dirust-tmp-1-2"), b"t");
    let r = run(&f, true, false);
    assert_eq!(files(&f, &r), ["NODE_MODULES.js"]);
    assert!(r.skipped.is_empty(), "{:?}", r.skipped);
    let r = run(&f, true, true);
    assert_eq!(files(&f, &r), [".x", "NODE_MODULES.js"]);
}

#[test]
fn in_progress_downloads_are_in_use() {
    let f = fixture();
    for name in [
        "big.zip.crdownload",
        "f.PART",
        "movie.mkv",
        "movie.mkv.part",
        "old.pdf",
    ] {
        old_file(&f.src.join(name), b"x");
    }
    fs::write(f.src.join("fresh.pdf"), b"new").unwrap();
    let r = run(&f, false, false);
    assert_eq!(files(&f, &r), ["old.pdf"]);
    let in_use: Vec<_> = skips(&f, &r)
        .into_iter()
        .filter(|(_, reason)| *reason == SkipReason::InUse)
        .map(|(p, _)| p)
        .collect();
    assert_eq!(
        in_use,
        [
            "big.zip.crdownload",
            "f.PART",
            "fresh.pdf",
            "movie.mkv",
            "movie.mkv.part"
        ]
    );
}

#[test]
fn future_mtime_is_in_use() {
    let f = fixture();
    let path = f.src.join("future.pdf");
    fs::write(&path, b"x").unwrap();
    fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(SystemTime::now() + Duration::from_secs(86_400))
        .unwrap();
    let r = run(&f, false, false);
    assert_eq!(
        skips(&f, &r),
        [("future.pdf".to_owned(), SkipReason::InUse)]
    );
}

#[test]
fn projects_and_bundles_are_opaque() {
    let f = fixture();
    old_file(&f.src.join("proj/Cargo.toml"), b"");
    old_file(&f.src.join("proj/src/x.rs"), b"");
    old_file(&f.src.join("repo/.git/HEAD"), b"");
    old_file(&f.src.join("repo/file.txt"), b"");
    old_file(&f.src.join("Foo.app/Contents/x"), b"");
    old_file(&f.src.join("vs/a.sln"), b"");
    old_file(&f.src.join("vs/main.cs"), b"");
    old_file(&f.src.join("plain/ok.txt"), b"");
    let r = run(&f, true, false);
    assert_eq!(files(&f, &r), ["plain/ok.txt"]);
    assert_eq!(
        skips(&f, &r),
        [
            ("Foo.app".to_owned(), SkipReason::OpaqueDir),
            ("proj".to_owned(), SkipReason::OpaqueDir),
            ("repo".to_owned(), SkipReason::OpaqueDir),
            ("vs".to_owned(), SkipReason::OpaqueDir),
        ]
    );
}

#[test]
fn files_are_sorted_by_path_bytes() {
    let f = fixture();
    for name in ["b", "a", "c"] {
        old_file(&f.src.join(name), b"x");
    }
    let r = run(&f, false, false);
    assert_eq!(files(&f, &r), ["a", "b", "c"]);
}

#[test]
fn stamps_match_metadata() {
    let f = fixture();
    old_file(&f.src.join("a.bin"), b"12345");
    let r = run(&f, false, false);
    assert_eq!(r.files[0].stamp, RealFs.entry(&r.files[0].path).unwrap().1);
    assert_eq!(r.files[0].stamp.size, 5);
}

#[test]
fn bad_exclude_glob_is_reported() {
    let err = build_exclude(&["ok".to_owned(), "[a".to_owned()]).unwrap_err();
    assert_eq!(err.0, "[a");
}

#[cfg(unix)]
#[test]
fn unreadable_subfolder_is_skipped_not_fatal() {
    use std::os::unix::fs::PermissionsExt;
    let uid = std::process::Command::new("id").arg("-u").output().unwrap();
    if String::from_utf8_lossy(&uid.stdout).trim() == "0" {
        return;
    }
    let f = fixture();
    old_file(&f.src.join("locked/x.txt"), b"x");
    old_file(&f.src.join("a.txt"), b"a");
    fs::set_permissions(f.src.join("locked"), fs::Permissions::from_mode(0o000)).unwrap();
    let r = run(&f, true, false);
    fs::set_permissions(f.src.join("locked"), fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(files(&f, &r), ["a.txt"]);
    assert_eq!(
        skips(&f, &r),
        [("locked".to_owned(), SkipReason::Unreadable)]
    );
}

#[test]
fn missing_root_is_an_error() {
    let f = fixture();
    let exclude = build_exclude(&[]).unwrap();
    let result = scan(
        &f.base.join("nope"),
        &ScanOptions {
            recursive: false,
            include_hidden: false,
            exclude: &exclude,
            min_age: Duration::ZERO,
            now: SystemTime::now(),
            protected: &f.protected,
        },
    );
    assert!(result.is_err());
}
