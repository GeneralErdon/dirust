#![allow(clippy::unwrap_used, clippy::expect_used)]
//! M3 audit: break-it tests for the `usage` engine. They assert what
//! `2026-12-22-m3-usage-design.md` promises.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use dirust_core::fsops::{FileSystem, RealFs};
use dirust_core::usage::{Usage, UsageRequest, measure};
use proptest::prelude::*;

/// A file of `len` bytes, synced so its blocks are allocated.
fn file(root: &Path, rel: &str, len: usize) -> PathBuf {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut f = fs::File::create(&path).unwrap();
    f.write_all(&vec![b'x'; len]).unwrap();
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

/// Everything observable, to compare two runs.
fn snapshot(u: &Usage) -> String {
    format!(
        "{:?}",
        (
            &u.totals,
            u.overhead_bytes,
            &u.categories,
            &u.largest_folders,
            &u.largest_files,
            &u.unreadable,
            &u.other_filesystems,
            u.tree(100, 1000),
        )
    )
}

/// What §3.4 and §4 promise for any folder, whatever the platform.
fn check(u: &Usage, depth: usize, top: usize) {
    let total = u.totals.disk_bytes;
    let bytes: u64 = u.categories.iter().map(|c| c.disk_bytes).sum();
    assert_eq!(total, bytes + u.overhead_bytes, "categories + overhead");
    let files: u64 = u.categories.iter().map(|c| c.files).sum();
    assert_eq!(u.totals.files, files, "files per category");
    assert!(u.categories.iter().all(|c| c.files > 0));
    assert!(
        u.categories
            .windows(2)
            .all(|w| w[0].disk_bytes >= w[1].disk_bytes)
    );
    assert!(u.largest_files.iter().all(|f| f.disk_bytes > 0));
    assert!(u.largest_folders.iter().all(|f| f.disk_bytes > 0));

    let tree = u.tree(depth, top);
    assert!(
        tree.rows.len() <= top + 100 * depth,
        "{} rows for depth {depth}, top {top}",
        tree.rows.len()
    );
    if depth == 0 {
        assert!(tree.rows.is_empty());
        return;
    }
    let first: Vec<_> = tree.rows.iter().filter(|r| r.depth == 1).collect();
    assert!(first.len() <= top);
    assert_eq!(
        first.iter().map(|r| r.disk_bytes).sum::<u64>() + tree.smaller.disk_bytes + tree.own_bytes,
        total,
        "first level adds up"
    );
    for (i, row) in tree.rows.iter().enumerate() {
        assert_eq!(row.path.components().count(), row.depth);
        if row.depth > 1 {
            assert!(row.disk_bytes > 0);
            assert!(u128::from(row.disk_bytes) * 100 >= u128::from(total));
        }
        // Display order: the subfolders follow their folder.
        let children: Vec<_> = tree.rows[i + 1..]
            .iter()
            .take_while(|r| r.depth > row.depth)
            .filter(|r| r.depth == row.depth + 1)
            .collect();
        assert!(
            children
                .iter()
                .all(|c| c.path.parent() == Some(row.path.as_path()))
        );
        assert!(children.len() <= top);
        assert!(
            children
                .windows(2)
                .all(|w| w[0].disk_bytes >= w[1].disk_bytes)
        );
        match &row.smaller {
            Some(rest) => assert_eq!(
                children.iter().map(|c| c.disk_bytes).sum::<u64>()
                    + rest.disk_bytes
                    + row.own_bytes,
                row.disk_bytes,
                "{} adds up",
                row.path.display()
            ),
            None => assert_eq!(row.depth, depth, "only absent at the last level"),
        }
    }
}

// ------------------------------------------------------- random trees

#[derive(Debug, Clone)]
enum Op {
    Dir(Vec<usize>),
    File(Vec<usize>, usize),
    /// Another name for one of the files made before (Unix).
    Link(Vec<usize>, usize),
    /// A dangling symlink (Unix).
    Symlink(Vec<usize>),
}

const NAMES: [&str; 7] = ["a", "b.mp4", "B", ".h", "c d.txt", "é.jpg", "Cargo.toml"];

fn ops() -> impl Strategy<Value = Vec<Op>> {
    let path = || prop::collection::vec(0..NAMES.len(), 1..5);
    let size = prop::sample::select(vec![0, 1, 511, 4096, 4097, 20_000, 70_000]);
    let op = prop_oneof![
        1 => path().prop_map(Op::Dir),
        4 => (path(), size).prop_map(|(p, s)| Op::File(p, s)),
        2 => (path(), any::<usize>()).prop_map(|(p, n)| Op::Link(p, n)),
        1 => path().prop_map(Op::Symlink),
    ];
    prop::collection::vec(op, 0..25)
}

/// Do what is possible; steps that collide with an earlier one are skipped.
fn build(root: &Path, ops: &[Op]) {
    let at = |parts: &[usize]| -> PathBuf {
        let mut path = root.to_path_buf();
        path.extend(parts.iter().map(|&i| NAMES[i]));
        path
    };
    let mut files: Vec<PathBuf> = Vec::new();
    for op in ops {
        let (Op::Dir(parts) | Op::File(parts, _) | Op::Link(parts, _) | Op::Symlink(parts)) = op;
        let path = at(parts);
        if fs::symlink_metadata(&path).is_ok()
            || fs::create_dir_all(path.parent().unwrap()).is_err()
        {
            continue;
        }
        match op {
            Op::Dir(_) => fs::create_dir(&path).unwrap(),
            Op::File(_, len) => {
                let mut f = fs::File::create(&path).unwrap();
                f.write_all(&vec![b'x'; *len]).unwrap();
                f.sync_all().unwrap();
                files.push(path);
            }
            Op::Link(_, n) => {
                if cfg!(unix) && !files.is_empty() {
                    fs::hard_link(&files[n % files.len()], &path).unwrap();
                }
            }
            Op::Symlink(_) => {
                #[cfg(unix)]
                std::os::unix::fs::symlink("nowhere", &path).unwrap();
            }
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 40,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn random_trees_add_up(ops in ops(), depth in 0usize..6, top in 1usize..5) {
        let (_d, r) = root();
        build(&r, &ops);
        let u = run(&r, top);
        check(&u, depth, top);
        prop_assert!(u.largest_files.len() <= top && u.largest_folders.len() <= top);
        prop_assert_eq!(snapshot(&u), snapshot(&run(&r, top)));
        #[cfg(unix)]
        unix::compare_with_model(&r, depth, top);
    }
}

// ------------------------------------------------------- shapes and sizes

#[test]
fn fifty_thousand_subfolders() {
    let (_d, r) = root();
    for i in 0..50_000 {
        fs::create_dir(r.join(format!("wide-{i:05}"))).unwrap();
    }
    file(&r, "wide-31415/x.bin", 300_000);
    let u = run(&r, 10);
    assert_eq!(u.totals.folders, 50_000);
    let tree = u.tree(100, 10);
    assert_eq!(tree.rows.len(), 10);
    assert_eq!(tree.rows[0].path, Path::new("wide-31415"));
    assert_eq!(tree.smaller.folders, 49_990);
    check(&u, 100, 10);
}

#[test]
fn row_bound_holds_when_every_level_is_full() {
    let (_d, r) = root();
    // 90 chains, each a bit over 1% of the total, five levels deep.
    for i in 0..90 {
        file(&r, &format!("big/{i:02}/a/b/c/f.bin"), 1 << 19);
    }
    for i in 0..150 {
        fs::create_dir(r.join(format!("empty{i:03}"))).unwrap();
    }
    let u = run(&r, 1000);
    for depth in [0, 1, 2, 3, 5, 100] {
        for top in [1, 10, 100, 1000] {
            check(&u, depth, top);
        }
    }
    assert_eq!(u.tree(100, 1000).rows.len(), 151 + 90 * 4);
}

#[test]
fn just_under_one_percent_is_summed() {
    let (_d, r) = root();
    for i in 0..120 {
        file(&r, &format!("big/{i:03}/f.bin"), 1 << 16);
    }
    let u = run(&r, 1000);
    let tree = u.tree(2, 1000);
    assert_eq!(tree.rows.len(), 1, "each of the 120 is under 1%");
    assert_eq!(tree.rows[0].smaller.as_ref().unwrap().folders, 120);
    check(&u, 2, 1000);
}

#[test]
fn ninety_percent_rule_at_every_level_of_a_chain() {
    let (_d, r) = root();
    file(&r, "a/b/c/big.bin", 4 << 20);
    file(&r, "a/b/more.bin", 3 << 20);
    file(&r, "a/little.txt", 4096);
    let got: Vec<PathBuf> = run(&r, 10)
        .largest_folders
        .into_iter()
        .map(|f| f.path)
        .collect();
    // `a` is nearly all `a/b`; `a/b` is not nearly all `a/b/c`.
    let want: Vec<PathBuf> = vec![
        ["a", "b"].iter().collect(),
        ["a", "b", "c"].iter().collect(),
    ];
    assert_eq!(got, want);
}

#[test]
fn zero_length_files_only() {
    let (_d, r) = root();
    for i in 0..30 {
        file(&r, &format!("d{}/f{i}.txt", i % 3), 0);
    }
    let u = run(&r, 5);
    assert_eq!(u.totals.files, 30);
    assert_eq!(u.totals.apparent_bytes, 0);
    assert!(u.largest_files.is_empty());
    assert_eq!(u.categories.len(), 1);
    assert_eq!(u.tree(1, 5).rows.iter().map(|r| r.files).sum::<u64>(), 30);
    check(&u, 3, 5);
}

#[test]
fn result_does_not_depend_on_the_number_of_threads() {
    let (_d, r) = root();
    for i in 0..8 {
        fs::create_dir(r.join(format!("p{i:02}"))).unwrap();
    }
    for i in 0..40 {
        let first = file(&r, &format!("p{:02}/s{i}/f.bin", i % 8), 8192);
        if cfg!(unix) {
            fs::hard_link(&first, r.join(format!("p{:02}/again{i}.txt", (i * 5) % 8))).unwrap();
        }
    }
    let with = |threads| {
        rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()
            .unwrap()
            .install(|| snapshot(&run(&r, 7)))
    };
    let one = with(1);
    for _ in 0..10 {
        assert_eq!(with(8), one);
    }
}

#[test]
fn entries_vanishing_during_the_walk() {
    let (_d, r) = root();
    for i in 0..20 {
        file(&r, &format!("stable/s{i}/f.bin"), 4096);
    }
    let churn = r.join("churn");
    fs::create_dir(&churn).unwrap();
    let stop = AtomicBool::new(false);
    std::thread::scope(|s| {
        for t in 0..3 {
            let (stop, churn) = (&stop, &churn);
            s.spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    let dir = churn.join(format!("t{t}"));
                    for i in 0..15 {
                        let sub = dir.join(format!("n{i}"));
                        let _ = fs::create_dir_all(&sub);
                        let _ = fs::write(sub.join("x.bin"), b"x");
                    }
                    let _ = fs::remove_dir_all(&dir);
                }
            });
        }
        // Stop the churn before a failed check unwinds, or the scope hangs.
        let results: Vec<_> = (0..150)
            .map(|_| {
                let req = UsageRequest {
                    source: r.clone(),
                    top: 10,
                };
                measure(&req, &RealFs)
            })
            .collect();
        stop.store(true, Ordering::Relaxed);
        for u in results {
            let u = u.unwrap();
            check(&u, 4, 10);
            let tree = u.tree(1, 10);
            let stable = tree.rows.iter().find(|n| n.path == Path::new("stable"));
            assert_eq!(stable.unwrap().files, 20);
            // Windows refuses access to entries being deleted.
            if cfg!(unix) {
                assert_eq!(u.unreadable.count, 0, "{:?}", u.unreadable.paths);
            }
        }
    });
}

#[cfg(unix)]
mod unix {
    use super::*;
    use std::collections::{BTreeMap, HashSet};
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};

    use dirust_core::classify::category_of;

    #[derive(Default)]
    struct Node {
        total: u64,
        own: u64,
        files: u64,
    }

    /// All entries below `dir`, by depth and then name: the walk order.
    fn entries(root: &Path) -> Vec<(PathBuf, fs::Metadata)> {
        let mut found = Vec::new();
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                let meta = fs::symlink_metadata(&path).unwrap();
                if meta.is_dir() {
                    stack.push(path.clone());
                }
                found.push((path.strip_prefix(root).unwrap().to_path_buf(), meta));
            }
        }
        found.sort_by_key(|(p, _)| (p.components().count(), p.clone()));
        found
    }

    /// A slow, separate implementation of §3 and §4.
    pub fn compare_with_model(root: &Path, depth: usize, top: usize) {
        let size = |m: &fs::Metadata| m.blocks() * 512;
        let mut nodes: BTreeMap<PathBuf, Node> = BTreeMap::new();
        let root_size = size(&fs::symlink_metadata(root).unwrap());
        nodes.entry(PathBuf::new()).or_default().own = root_size;
        let (mut overhead, mut apparent, mut others, mut links) = (root_size, 0, 0, 0);
        let mut seen = HashSet::new();
        let mut files: Vec<(PathBuf, u64)> = Vec::new();
        let mut categories: BTreeMap<String, (u64, u64)> = BTreeMap::new();
        for (path, meta) in entries(root) {
            let parent = path.parent().unwrap().to_path_buf();
            if meta.is_dir() {
                overhead += size(&meta);
                nodes.entry(path).or_default().own += size(&meta);
            } else if !meta.is_file() {
                overhead += size(&meta);
                others += 1;
                nodes.get_mut(&parent).unwrap().own += size(&meta);
            } else if seen.insert((meta.dev(), meta.ino())) {
                apparent += meta.len();
                let node = nodes.get_mut(&parent).unwrap();
                node.own += size(&meta);
                node.files += 1;
                let category = category_of(path.file_name().unwrap());
                let slot = categories.entry(category.as_str().to_owned()).or_default();
                slot.0 += 1;
                slot.1 += size(&meta);
                files.push((path, size(&meta)));
            } else {
                links += 1;
            }
        }
        let direct: Vec<(PathBuf, u64, u64)> = nodes
            .iter()
            .map(|(p, n)| (p.clone(), n.own, n.files))
            .collect();
        for (path, own, count) in &direct {
            for up in path.ancestors() {
                let node = nodes.get_mut(up).unwrap();
                node.total += own;
                if up != path {
                    node.files += count;
                }
            }
        }
        let total = nodes[Path::new("")].total;

        let u = run(root, 1000);
        assert_eq!(u.totals.disk_bytes, total);
        assert_eq!(u.overhead_bytes, overhead);
        assert_eq!(u.totals.apparent_bytes, apparent);
        assert_eq!(u.totals.other_entries, others);
        assert_eq!(u.totals.hard_links, links);
        assert_eq!(u.totals.files, files.len() as u64);
        assert_eq!(u.totals.folders, nodes.len() as u64 - 1);
        let got: BTreeMap<String, (u64, u64)> = u
            .categories
            .iter()
            .map(|c| (c.category.as_str().to_owned(), (c.files, c.disk_bytes)))
            .collect();
        assert_eq!(got, categories);

        // Files as a set: the order of ties has its own test.
        files.retain(|(_, bytes)| *bytes > 0);
        files.sort();
        let mut got: Vec<(PathBuf, u64)> = u
            .largest_files
            .iter()
            .map(|f| (f.path.clone(), f.disk_bytes))
            .collect();
        got.sort();
        assert_eq!(got, files);

        let children = |of: &Path| -> Vec<(&PathBuf, &Node)> {
            let mut found: Vec<_> = nodes
                .iter()
                .filter(|(p, _)| p.parent() == Some(of))
                .collect();
            found.sort_by(|a, b| b.1.total.cmp(&a.1.total).then_with(|| a.0.cmp(b.0)));
            found
        };
        let mut folders: Vec<(PathBuf, u64, u64)> = nodes
            .iter()
            .filter(|(p, n)| {
                !p.as_os_str().is_empty()
                    && n.total > 0
                    && children(p).iter().all(|(_, c)| c.total * 10 < n.total * 9)
            })
            .map(|(p, n)| (p.clone(), n.total, n.files))
            .collect();
        folders.sort_by_key(|(p, bytes, _)| {
            (std::cmp::Reverse(*bytes), p.components().count(), p.clone())
        });
        let got: Vec<(PathBuf, u64, u64)> = u
            .largest_folders
            .iter()
            .map(|f| (f.path.clone(), f.disk_bytes, f.files))
            .collect();
        assert_eq!(got, folders);

        let mut want = Vec::new();
        let mut stack = vec![(PathBuf::new(), 0usize)];
        while let Some((path, level)) = stack.pop() {
            let mut rest = None;
            if level < depth {
                let all = children(&path);
                let shown = all
                    .iter()
                    .take(top)
                    .filter(|(_, n)| level == 0 || (n.total > 0 && n.total * 100 >= total))
                    .count();
                rest = Some((
                    (all.len() - shown) as u64,
                    all[shown..].iter().map(|(_, n)| n.total).sum::<u64>(),
                ));
                stack.extend(
                    all[..shown]
                        .iter()
                        .rev()
                        .map(|(p, _)| ((*p).clone(), level + 1)),
                );
            }
            if level > 0 {
                let n = &nodes[&path];
                want.push((path, level, n.total, n.own, n.files, rest));
            }
        }
        let got: Vec<_> = u
            .tree(depth, top)
            .rows
            .into_iter()
            .map(|r| {
                let rest = r.smaller.map(|s| (s.folders, s.disk_bytes));
                (r.path, r.depth, r.disk_bytes, r.own_bytes, r.files, rest)
            })
            .collect();
        assert_eq!(got, want);
    }

    /// §4: "Ties: walk order", and the walk is in name order.
    #[test]
    fn ties_keep_name_order_when_one_file_has_several_names() {
        let (_d, r) = root();
        file(&r, "a.bin", 16_384);
        let z = file(&r, "z.bin", 16_384);
        fs::create_dir(r.join("sub")).unwrap();
        fs::hard_link(&z, r.join("sub/z2.bin")).unwrap();
        let paths = |top| -> Vec<PathBuf> {
            run(&r, top)
                .largest_files
                .into_iter()
                .map(|f| f.path)
                .collect()
        };
        assert_eq!(paths(10), [Path::new("a.bin"), Path::new("z.bin")]);
        assert_eq!(paths(1), [Path::new("a.bin")]);
    }

    #[test]
    fn hard_links_over_many_folders_belong_to_the_first_path() {
        let (_d, r) = root();
        let deep = file(&r, "a/x/y/movie.mp4", 200_000);
        for i in 0..30 {
            let dir = r.join(format!("m{i:02}/n"));
            fs::create_dir_all(&dir).unwrap();
            fs::hard_link(&deep, dir.join("copy.txt")).unwrap();
            fs::hard_link(&deep, dir.join("also.jpg")).unwrap();
        }
        for _ in 0..20 {
            let u = run(&r, 10);
            assert_eq!((u.totals.files, u.totals.hard_links), (1, 60));
            assert_eq!(u.totals.apparent_bytes, 200_000);
            assert_eq!(u.largest_files.len(), 1);
            assert_eq!(u.largest_files[0].path, Path::new("m00/n/also.jpg"));
            assert_eq!(u.categories.len(), 1);
            check(&u, 3, 10);
        }
    }

    #[test]
    fn a_name_outside_the_folder_is_not_a_further_name() {
        let (_d, r) = root();
        let f = file(&r, "out/f.bin", 50_000);
        fs::create_dir(r.join("in")).unwrap();
        fs::hard_link(&f, r.join("in/f.bin")).unwrap();
        let u = run(&r.join("in"), 10);
        assert_eq!((u.totals.files, u.totals.hard_links), (1, 0));
        assert_eq!(u.totals.apparent_bytes, 50_000);
    }

    /// Deeper than `PATH_MAX`: what cannot be reached is said, not dropped.
    #[test]
    fn deeper_than_path_max_is_counted_or_reported() {
        let (_d, r) = root();
        let part = "p".repeat(100);
        let chain = |name: &str, levels: usize| {
            let mut path = r.join(name);
            for _ in 0..levels {
                path.push(&part);
            }
            fs::create_dir_all(&path).unwrap();
            path
        };
        // Within `PATH_MAX` (1024 on macOS, 4096 on Linux) each, not joined.
        let levels = if cfg!(target_os = "linux") { 30 } else { 7 };
        let low = chain("low", levels);
        file(&low, "deep.bin", 100_000);
        let high = chain("high", levels);
        fs::rename(r.join("low"), high.join("low")).unwrap();
        file(&r, "top.bin", 4096);
        let u = run(&r, 10);
        assert!(
            u.totals.files == 2 || u.unreadable.count > 0,
            "deep.bin was dropped without a word: {:?}",
            u.totals
        );
        check(&u, 100, 10);
    }

    #[test]
    fn listable_but_not_searchable_folder() {
        let (_d, r) = root();
        for i in 0..25 {
            file(&r, &format!("half/f{i:02}.bin"), 4096);
        }
        let half = r.join("half");
        fs::set_permissions(&half, fs::Permissions::from_mode(0o444)).unwrap();
        let is_root = fs::symlink_metadata(half.join("f00.bin")).is_ok();
        let u = run(&r, 10);
        fs::set_permissions(&half, fs::Permissions::from_mode(0o755)).unwrap();
        if is_root {
            return;
        }
        assert_eq!(u.totals.files, 0);
        assert_eq!(u.unreadable.count, 25);
        assert_eq!(u.unreadable.paths.len(), 10, "up to 10 are listed");
        assert_eq!(u.unreadable.paths[0], Path::new("half/f00.bin"));
        check(&u, 2, 10);
    }

    #[test]
    fn special_entries_are_other_entries() {
        let (_d, r) = root();
        let _socket = std::os::unix::net::UnixListener::bind(r.join("s")).unwrap();
        symlink("s", r.join("link.mp4")).unwrap();
        symlink("link-loop", r.join("link-loop")).unwrap();
        let u = run(&r, 10);
        assert_eq!((u.totals.files, u.totals.other_entries), (0, 3));
        assert_eq!(u.totals.apparent_bytes, 0);
        assert_eq!(u.totals.disk_bytes, u.overhead_bytes);
        assert_eq!(u.unreadable.count, 0);
    }
}
