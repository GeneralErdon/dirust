#![allow(clippy::unwrap_used, clippy::expect_used)]
//! M3 `usage`: what takes space in a folder.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use dirust_core::classify::Category;
use dirust_core::fsops::{FileSystem, RealFs};
use dirust_core::organize::OrganizeError;
use dirust_core::usage::{Usage, UsageRequest, measure};

const KB: usize = 1024;

/// A file of `kb` KiB, synced so the filesystem has allocated its blocks.
fn file(root: &Path, rel: &str, kb: usize) -> PathBuf {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut f = fs::File::create(&path).unwrap();
    // Not zeros: some filesystems store those as holes.
    f.write_all(&vec![b'x'; kb * KB]).unwrap();
    f.sync_all().unwrap();
    path
}

fn root() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = RealFs.canonicalize(dir.path()).unwrap();
    (dir, path)
}

fn run(root: &Path, top: usize) -> Usage {
    let req = UsageRequest {
        source: root.to_path_buf(),
        top,
    };
    measure(&req, &RealFs).unwrap()
}

fn names(paths: impl IntoIterator<Item = PathBuf>) -> Vec<String> {
    paths
        .into_iter()
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .collect()
}

fn check_sums(u: &Usage) {
    let by_category: u64 = u.categories.iter().map(|c| c.disk_bytes).sum();
    assert_eq!(u.totals.disk_bytes, by_category + u.overhead_bytes);
    let files: u64 = u.categories.iter().map(|c| c.files).sum();
    assert_eq!(u.totals.files, files);
}

#[test]
fn counts_hidden_files_and_projects() {
    let (_d, r) = root();
    file(&r, ".cache/blob.bin", 64);
    file(&r, "app/Cargo.toml", 4);
    file(&r, "app/node_modules/x/lib.js", 128);
    file(&r, "movie.mp4", 256);
    let u = run(&r, 10);
    assert_eq!(u.totals.files, 4);
    assert_eq!(u.totals.folders, 4);
    assert_eq!(u.totals.apparent_bytes, ((64 + 4 + 128 + 256) * KB) as u64);
    assert!(u.totals.disk_bytes >= u.totals.apparent_bytes);
    assert_eq!(u.categories[0].category, Category::Video);
    check_sums(&u);
}

#[test]
fn largest_files_are_ranked_and_capped() {
    let (_d, r) = root();
    for (i, kb) in [16, 512, 64, 256].into_iter().enumerate() {
        file(&r, &format!("d{i}/f{kb}.bin"), kb);
    }
    file(&r, "empty.txt", 0);
    let u = run(&r, 2);
    let got = names(u.largest_files.iter().map(|f| f.path.clone()));
    assert_eq!(got, ["d1/f512.bin", "d3/f256.bin"]);
    let all = run(&r, 100);
    assert_eq!(all.largest_files.len(), 4, "zero-size files are left out");
}

#[test]
fn ties_keep_walk_order_past_the_cap() {
    let (_d, r) = root();
    for i in 0..60 {
        file(&r, &format!("d{:02}/f.bin", i), 16);
    }
    let got = names(run(&r, 3).largest_files.into_iter().map(|f| f.path));
    assert_eq!(got, ["d00/f.bin", "d01/f.bin", "d02/f.bin"]);
}

#[test]
fn a_folder_dominated_by_one_subfolder_is_not_listed() {
    let (_d, r) = root();
    file(&r, "wrap/inner/big1.bin", 256);
    file(&r, "wrap/inner/big2.bin", 256);
    file(&r, "even/a/1.bin", 200);
    file(&r, "even/b/1.bin", 200);
    let got = names(run(&r, 10).largest_folders.into_iter().map(|f| f.path));
    assert_eq!(got, ["wrap/inner", "even", "even/a", "even/b"]);
}

#[test]
fn a_folder_with_many_loose_files_stays_listed() {
    let (_d, r) = root();
    file(&r, "Downloads/videos/1.bin", 510);
    file(&r, "Downloads/loose.bin", 490);
    let got = names(run(&r, 10).largest_folders.into_iter().map(|f| f.path));
    assert_eq!(got, ["Downloads", "Downloads/videos"]);
}

#[test]
fn nested_empty_folders_do_not_flood_the_tree() {
    let (_d, r) = root();
    for i in 0..6 {
        for j in 0..6 {
            for k in 0..6 {
                fs::create_dir_all(r.join(format!("{i}/{j}/{k}"))).unwrap();
            }
        }
    }
    let u = run(&r, 100);
    // Where folders take no space (btrfs, NTFS) only the first level shows.
    if u.totals.disk_bytes == 0 {
        assert_eq!(u.tree(100, 100).rows.len(), 6);
    }
    assert!(u.tree(100, 100).rows.len() <= 6 + 100 * 3);
}

#[test]
fn tree_is_in_display_order_with_the_rest_summed() {
    let (_d, r) = root();
    file(&r, "a/x/1.bin", 600);
    file(&r, "a/tiny/1.bin", 1);
    file(&r, "a/2.bin", 200);
    file(&r, "b/1.bin", 400);
    file(&r, "c/1.bin", 100);
    let u = run(&r, 10);
    let tree = u.tree(2, 2);
    let rows: Vec<(String, usize)> = tree
        .rows
        .iter()
        .map(|n| (names([n.path.clone()]).remove(0), n.depth))
        .collect();
    let want = [("a", 1), ("a/x", 2), ("b", 1)].map(|(p, d)| (p.to_owned(), d));
    assert_eq!(rows, want);
    assert_eq!(tree.smaller.folders, 1, "c is over the cap of 2");
    let a = tree.rows[0].smaller.as_ref().unwrap();
    assert_eq!(a.folders, 1, "tiny is under 1%");
    assert!(tree.rows[1].smaller.is_none(), "beyond the depth");
    assert!(tree.rows[0].own_bytes >= 200 * KB as u64);
    assert!(tree.rows[0].own_bytes < 600 * KB as u64);
    assert_eq!(tree.rows[0].files, 3);
    let shown: u64 = tree
        .rows
        .iter()
        .filter(|n| n.depth == 1)
        .map(|n| n.disk_bytes)
        .sum();
    assert_eq!(
        shown + tree.smaller.disk_bytes + tree.own_bytes,
        u.totals.disk_bytes
    );
    assert!(u.tree(0, 10).rows.is_empty());
}

#[test]
fn empty_folder_is_all_zeros() {
    let (_d, r) = root();
    let u = run(&r, 10);
    assert_eq!(u.totals.files, 0);
    assert_eq!(u.totals.folders, 0);
    assert!(u.categories.is_empty());
    assert!(u.largest_files.is_empty() && u.largest_folders.is_empty());
    assert!(u.tree(2, 10).rows.is_empty());
}

#[test]
fn missing_and_not_a_folder() {
    let (_d, r) = root();
    let f = file(&r, "f.txt", 1);
    let req = |source| UsageRequest { source, top: 1 };
    assert!(matches!(
        measure(&req(r.join("nope")), &RealFs),
        Err(OrganizeError::SourceNotFound(_))
    ));
    assert!(matches!(
        measure(&req(f), &RealFs),
        Err(OrganizeError::SourceNotADirectory(_))
    ));
}

#[test]
fn deep_chain_does_not_overflow() {
    let (_d, r) = root();
    let depth = if cfg!(windows) { 60 } else { 400 };
    let mut deep = r.clone();
    for _ in 0..depth {
        deep.push("d");
    }
    fs::create_dir_all(&deep).unwrap();
    file(&deep, "end.bin", 64);
    let u = run(&r, 5);
    assert_eq!(u.totals.folders, depth);
    assert_eq!(u.totals.files, 1);
    // Every folder but the last is dominated by its only subfolder.
    assert!(u.largest_folders[0].path.components().count() > 1);
    assert_eq!(
        u.tree(100, 5).rows.len(),
        usize::try_from(depth.min(100)).unwrap()
    );
}

#[cfg(unix)]
mod unix {
    use super::*;
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};

    #[test]
    fn disk_size_is_the_allocated_blocks() {
        let (_d, r) = root();
        let f = file(&r, "a.bin", 33);
        let u = run(&r, 1);
        let blocks = fs::metadata(&f).unwrap().blocks() * 512;
        assert_eq!(u.largest_files[0].disk_bytes, blocks);
        assert_eq!(u.largest_files[0].apparent_bytes, 33 * KB as u64);
    }

    #[test]
    fn hard_links_count_once_for_the_shallowest_name() {
        let (_d, r) = root();
        let deep = file(&r, "a/deep/data.mp4", 256);
        fs::create_dir(r.join("z")).unwrap();
        fs::hard_link(&deep, r.join("z/again.mp4")).unwrap();
        fs::hard_link(&deep, r.join("z/more.mp4")).unwrap();
        let u = run(&r, 10);
        assert_eq!(u.totals.files, 1);
        assert_eq!(u.totals.hard_links, 2);
        assert_eq!(u.totals.apparent_bytes, 256 * KB as u64);
        let got = names(u.largest_files.iter().map(|f| f.path.clone()));
        assert_eq!(got, ["z/again.mp4"]);
        check_sums(&u);
        assert_eq!(u.tree(1, 10).rows[0].path, Path::new("z"));
    }

    #[test]
    fn symlinks_are_not_followed() {
        let (_d, r) = root();
        let (_e, outside) = root();
        file(&outside, "huge.bin", 512);
        symlink(&outside, r.join("dir-link")).unwrap();
        symlink(outside.join("huge.bin"), r.join("file-link")).unwrap();
        symlink(&r, r.join("loop")).unwrap();
        let u = run(&r, 10);
        assert_eq!(u.totals.files, 0);
        assert_eq!(u.totals.other_entries, 3);
        assert!(u.totals.disk_bytes < 100 * KB as u64);
        check_sums(&u);
    }

    #[test]
    fn a_symlink_given_as_source_is_resolved() {
        let (_d, r) = root();
        file(&r, "real/a.bin", 16);
        symlink(r.join("real"), r.join("link")).unwrap();
        let u = run(&r.join("link"), 10);
        assert_eq!(u.source, r.join("real"));
        assert_eq!(u.totals.files, 1);
    }

    #[test]
    fn unreadable_folders_are_reported() {
        let (_d, r) = root();
        file(&r, "ok.bin", 4);
        file(&r, "locked/secret.bin", 4);
        let locked = r.join("locked");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        let is_root = fs::read_dir(&locked).is_ok();
        let u = run(&r, 10);
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        if is_root {
            return;
        }
        assert_eq!(u.totals.files, 1);
        assert_eq!(u.unreadable.count, 1);
        assert_eq!(u.unreadable.paths, [PathBuf::from("locked")]);
    }

    #[test]
    fn sparse_files_rank_by_what_they_take() {
        let (_d, r) = root();
        let sparse = fs::File::create(r.join("sparse.img")).unwrap();
        sparse.set_len(1 << 30).unwrap();
        sparse.sync_all().unwrap();
        file(&r, "real.bin", 256);
        let allocated = fs::metadata(r.join("sparse.img")).unwrap().blocks() * 512;
        let u = run(&r, 10);
        assert_eq!(u.totals.apparent_bytes, (1 << 30) + 256 * KB as u64);
        if allocated < 1 << 18 {
            assert_eq!(u.largest_files[0].path, Path::new("real.bin"));
        }
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn non_utf8_names_keep_their_bytes() {
        let (_d, r) = root();
        let name = OsStr::from_bytes(b"caf\xe9.bin");
        fs::write(r.join(name), vec![b'x'; 8192]).unwrap();
        fs::File::open(r.join(name)).unwrap().sync_all().unwrap();
        assert_eq!(run(&r, 1).largest_files[0].path, Path::new(name));
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn other_filesystems_are_listed_not_entered() {
        // `/dev` holds other mounts (`/dev/shm`, `/dev/pts`) on every Linux.
        let dev = fs::metadata("/dev").unwrap().dev();
        let Ok(shm) = fs::symlink_metadata("/dev/shm") else {
            return;
        };
        if !shm.is_dir() || shm.dev() == dev {
            return;
        }
        let u = run(Path::new("/dev"), 5);
        assert!(u.other_filesystems.count >= 1);
        assert!(u.other_filesystems.paths.contains(&PathBuf::from("shm")));
    }
}
