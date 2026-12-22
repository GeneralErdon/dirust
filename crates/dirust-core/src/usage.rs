//! `usage`: what takes space in a folder (M3 design). Read-only.
//!
//! Unlike `organize::scan`, nothing is left out: hidden files, projects and
//! excluded names count. The walk goes level by level, reading the folders of
//! one level in parallel, and adds totals bottom-up in a loop: no recursion,
//! and results that do not depend on thread timing.

use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};

use rayon::prelude::*;
use serde::Serialize;

use crate::classify::{Category, category_of};
use crate::fsops::FileSystem;
use crate::fsops::disk::{device, disk_bytes, shared_id};
use crate::organize::OrganizeError;
use crate::organize::planner::{DirError, resolve_dir};

/// Most paths listed per reason in [`NotCounted`].
const MAX_LISTED: usize = 10;

/// What to measure.
#[derive(Debug, Clone)]
pub struct UsageRequest {
    /// The folder.
    pub source: PathBuf,
    /// Most entries in the "largest" lists.
    pub top: usize,
}

/// Totals, the folder itself included.
#[derive(Serialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct UsageTotals {
    /// Regular files; one with several hard links counts once.
    pub files: u64,
    /// Subfolders, at any depth.
    pub folders: u64,
    /// Symlinks and special entries.
    pub other_entries: u64,
    /// Further names of files already counted.
    pub hard_links: u64,
    /// Space taken on disk.
    pub disk_bytes: u64,
    /// Sum of file lengths.
    pub apparent_bytes: u64,
}

/// Files of one category.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct CategoryUsage {
    /// The category.
    pub category: Category,
    /// Files.
    pub files: u64,
    /// Space on disk.
    pub disk_bytes: u64,
}

/// A folder with everything inside it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderUsage {
    /// Relative to the source.
    pub path: PathBuf,
    /// Space on disk.
    pub disk_bytes: u64,
    /// Files.
    pub files: u64,
}

/// A large file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileUsage {
    /// Relative to the source.
    pub path: PathBuf,
    /// Space on disk.
    pub disk_bytes: u64,
    /// Its length.
    pub apparent_bytes: u64,
}

/// Entries left out of the totals.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NotCounted {
    /// How many.
    pub count: u64,
    /// The first ones, relative to the source.
    pub paths: Vec<PathBuf>,
}

impl NotCounted {
    fn add(&mut self, path: impl FnOnce() -> PathBuf) {
        self.count += 1;
        if self.paths.len() < MAX_LISTED {
            self.paths.push(path());
        }
    }
}

/// Folders left out of a tree, summed.
#[derive(Serialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct Smaller {
    /// How many.
    pub folders: u64,
    /// Space on disk.
    pub disk_bytes: u64,
}

/// One folder of a [`Tree`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeRow {
    /// Relative to the source.
    pub path: PathBuf,
    /// 1 for direct subfolders of the source.
    pub depth: usize,
    /// Space on disk, everything inside included.
    pub disk_bytes: u64,
    /// Space of what is directly inside, and of the folder itself.
    pub own_bytes: u64,
    /// Files, at any depth.
    pub files: u64,
    /// Its subfolders left out; `None` when they are beyond the depth.
    pub smaller: Option<Smaller>,
}

/// The largest folders in display order: each one before its subfolders.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tree {
    /// The folders.
    pub rows: Vec<TreeRow>,
    /// Direct subfolders of the source left out.
    pub smaller: Smaller,
    /// Space of what is directly in the source, and of the source itself.
    pub own_bytes: u64,
}

/// A walked folder. Parents come before their children, and siblings are
/// next to each other in name order.
#[derive(Debug, Clone)]
struct Folder {
    name: OsString,
    parent: usize,
    children: Range<usize>,
    own_bytes: u64,
    disk_bytes: u64,
    files: u64,
}

/// What takes space in a folder.
#[derive(Debug, Clone)]
pub struct Usage {
    /// The resolved folder.
    pub source: PathBuf,
    /// Totals.
    pub totals: UsageTotals,
    /// Space of folders, symlinks and special entries themselves.
    pub overhead_bytes: u64,
    /// Categories with files, largest first.
    pub categories: Vec<CategoryUsage>,
    /// Largest folders. One where a single subfolder holds 90% or more
    /// is left out in favour of that subfolder.
    pub largest_folders: Vec<FolderUsage>,
    /// Largest files.
    pub largest_files: Vec<FileUsage>,
    /// Folders and entries that could not be read.
    pub unreadable: NotCounted,
    /// Mount points of other filesystems, and btrfs subvolumes.
    pub other_filesystems: NotCounted,
    folders: Vec<Folder>,
}

/// A regular file seen by the walk.
struct Found {
    name: OsString,
    disk_bytes: u64,
    apparent_bytes: u64,
}

/// What one folder holds directly.
#[derive(Default)]
struct Listing {
    subfolders: Vec<(OsString, u64)>,
    /// Files and bytes per category, in `Category` order.
    categories: [(u64, u64); Category::ALL.len()],
    apparent_bytes: u64,
    other_entries: u64,
    other_bytes: u64,
    /// The largest files with a single name.
    largest: Vec<Found>,
    /// Files with several names, for the walk to count once.
    shared: Vec<((u64, u64), Found)>,
    unreadable: Vec<OsString>,
    other_filesystems: Vec<OsString>,
}

/// Keep the `top` largest, first come first on ties.
fn keep_largest<T>(items: &mut Vec<T>, top: usize, bytes: impl Fn(&T) -> u64) {
    items.sort_by_key(|item| std::cmp::Reverse(bytes(item)));
    items.truncate(top);
}

/// Read one folder. `Err` when it cannot be listed at all.
fn list(dir: &Path, on: Option<u64>, top: usize) -> io::Result<Listing> {
    let mut out = Listing::default();
    let mut entries = std::fs::read_dir(dir)?.collect::<io::Result<Vec<_>>>()?;
    entries.sort_by_cached_key(std::fs::DirEntry::file_name);
    for entry in entries {
        let name = entry.file_name();
        let path = entry.path();
        // Of the entry itself: symlinks are not followed.
        let meta = match entry.metadata() {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => {
                out.unreadable.push(name);
                continue;
            }
        };
        if meta.is_dir() {
            if device(&meta) == on {
                out.subfolders.push((name, disk_bytes(&path, &meta)));
            } else {
                out.other_filesystems.push(name);
            }
            continue;
        }
        let bytes = disk_bytes(&path, &meta);
        if !meta.is_file() {
            out.other_entries += 1;
            out.other_bytes = out.other_bytes.saturating_add(bytes);
            continue;
        }
        let found = Found {
            disk_bytes: bytes,
            apparent_bytes: meta.len(),
            name,
        };
        if let Some(id) = shared_id(&meta) {
            out.shared.push((id, found));
            continue;
        }
        out.count(&found);
        if bytes > 0 {
            out.largest.push(found);
        }
    }
    keep_largest(&mut out.largest, top, |f| f.disk_bytes);
    Ok(out)
}

impl Listing {
    fn count(&mut self, file: &Found) {
        let slot = &mut self.categories[category_of(&file.name) as usize];
        slot.0 += 1;
        slot.1 = slot.1.saturating_add(file.disk_bytes);
        self.apparent_bytes = self.apparent_bytes.saturating_add(file.apparent_bytes);
    }
}

/// Measure a folder.
pub fn measure(req: &UsageRequest, fs: &dyn FileSystem) -> Result<Usage, OrganizeError> {
    let source = resolve_dir(fs, &req.source).map_err(|e| match e {
        DirError::Missing => OrganizeError::SourceNotFound(req.source.clone()),
        DirError::NotADir => OrganizeError::SourceNotADirectory(req.source.clone()),
        DirError::Io(source) => OrganizeError::Io {
            path: req.source.clone(),
            source,
        },
    })?;
    let io_err = |cause| OrganizeError::Io {
        path: source.clone(),
        source: cause,
    };
    // On Windows this is the `\\?\` form: without it long paths fail, and
    // names ending in a dot or a space point to something else.
    let start = std::fs::canonicalize(&req.source).map_err(io_err)?;
    let meta = std::fs::symlink_metadata(&start).map_err(io_err)?;
    let on = device(&meta);
    let root_bytes = disk_bytes(&start, &meta);

    let mut walk = Walk::new(req.top, root_bytes);
    let first = list(&start, on, req.top).map_err(io_err)?;
    let mut level = walk.add_level(vec![(start, 0, Ok(first))]);
    while !level.is_empty() {
        let listed = level
            .into_par_iter()
            .map(|(path, at)| {
                let listing = list(&path, on, req.top);
                (path, at, listing)
            })
            .collect();
        level = walk.add_level(listed);
    }
    Ok(walk.finish(source))
}

/// A listed folder: its path, its index in `folders`, and what it holds.
type Listed = (PathBuf, usize, io::Result<Listing>);

/// The aggregates while walking.
struct Walk {
    top: usize,
    folders: Vec<Folder>,
    totals: UsageTotals,
    overhead_bytes: u64,
    categories: HashMap<Category, (u64, u64)>,
    /// Candidates for the largest files, with the folder holding each.
    largest: Vec<(usize, Found)>,
    seen: HashSet<(u64, u64)>,
    unreadable: NotCounted,
    other_filesystems: NotCounted,
}

impl Walk {
    fn new(top: usize, root_bytes: u64) -> Walk {
        Walk {
            top,
            folders: vec![Folder {
                name: OsString::new(),
                parent: 0,
                children: 0..0,
                own_bytes: root_bytes,
                disk_bytes: 0,
                files: 0,
            }],
            totals: UsageTotals::default(),
            overhead_bytes: root_bytes,
            categories: HashMap::new(),
            largest: Vec::new(),
            seen: HashSet::new(),
            unreadable: NotCounted::default(),
            other_filesystems: NotCounted::default(),
        }
    }

    /// Add the folders of one level; returns the next one.
    fn add_level(&mut self, listed: Vec<Listed>) -> Vec<(PathBuf, usize)> {
        let mut next = Vec::new();
        for (path, at, listing) in listed {
            match listing {
                Ok(listing) => self.add(&path, at, listing, &mut next),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(_) => self.unreadable.add(|| relative(&self.folders, at)),
            }
        }
        keep_largest(&mut self.largest, self.top, |(_, f)| f.disk_bytes);
        next
    }

    fn add(
        &mut self,
        path: &Path,
        at: usize,
        mut listing: Listing,
        next: &mut Vec<(PathBuf, usize)>,
    ) {
        for (id, file) in std::mem::take(&mut listing.shared) {
            if self.seen.insert(id) {
                listing.count(&file);
                if file.disk_bytes > 0 {
                    listing.largest.push(file);
                }
            } else {
                self.totals.hard_links += 1;
            }
        }
        let mut own = listing.other_bytes;
        for (category, (files, bytes)) in Category::ALL.into_iter().zip(listing.categories) {
            if files == 0 {
                continue;
            }
            let total = self.categories.entry(category).or_default();
            total.0 += files;
            total.1 = total.1.saturating_add(bytes);
            self.folders[at].files += files;
            own = own.saturating_add(bytes);
        }
        self.overhead_bytes = self.overhead_bytes.saturating_add(listing.other_bytes);
        self.totals.other_entries += listing.other_entries;
        self.totals.apparent_bytes = self
            .totals
            .apparent_bytes
            .saturating_add(listing.apparent_bytes);
        // Name order again, so ties do not depend on which files have links.
        listing.largest.sort_unstable_by(|a, b| a.name.cmp(&b.name));
        self.largest
            .extend(listing.largest.into_iter().map(|file| (at, file)));
        for name in &listing.unreadable {
            self.unreadable
                .add(|| relative(&self.folders, at).join(name));
        }
        for name in &listing.other_filesystems {
            self.other_filesystems
                .add(|| relative(&self.folders, at).join(name));
        }
        let start = self.folders.len();
        for (name, bytes) in listing.subfolders {
            next.push((path.join(&name), self.folders.len()));
            self.overhead_bytes = self.overhead_bytes.saturating_add(bytes);
            self.folders.push(Folder {
                name,
                parent: at,
                children: 0..0,
                own_bytes: bytes,
                disk_bytes: 0,
                files: 0,
            });
        }
        let end = self.folders.len();
        let folder = &mut self.folders[at];
        folder.children = start..end;
        folder.own_bytes = folder.own_bytes.saturating_add(own);
    }

    fn finish(mut self, source: PathBuf) -> Usage {
        // Children come after their parent, so one backwards pass adds all.
        for at in (0..self.folders.len()).rev() {
            let folder = &mut self.folders[at];
            folder.disk_bytes = folder.disk_bytes.saturating_add(folder.own_bytes);
            let (parent, bytes, files) = (folder.parent, folder.disk_bytes, folder.files);
            if at > 0 {
                let parent = &mut self.folders[parent];
                parent.disk_bytes = parent.disk_bytes.saturating_add(bytes);
                parent.files += files;
            }
        }
        let folders = self.folders;
        self.totals.disk_bytes = folders[0].disk_bytes;
        self.totals.files = folders[0].files;
        self.totals.folders = folders.len() as u64 - 1;

        let mut categories: Vec<CategoryUsage> = Category::ALL
            .into_iter()
            .filter_map(|category| {
                let &(files, disk_bytes) = self.categories.get(&category)?;
                Some(CategoryUsage {
                    category,
                    files,
                    disk_bytes,
                })
            })
            .collect();
        categories.sort_by_key(|c| std::cmp::Reverse(c.disk_bytes));

        let mut largest: Vec<usize> = (1..folders.len())
            .filter(|&at| {
                let folder = &folders[at];
                let most = folder.disk_bytes - folder.disk_bytes / 10;
                folder.disk_bytes > 0
                    && folders[folder.children.clone()]
                        .iter()
                        .all(|child| child.disk_bytes < most)
            })
            .collect();
        keep_largest(&mut largest, self.top, |&at| folders[at].disk_bytes);

        Usage {
            source,
            totals: self.totals,
            overhead_bytes: self.overhead_bytes,
            categories,
            largest_folders: largest
                .into_iter()
                .map(|at| FolderUsage {
                    path: relative(&folders, at),
                    disk_bytes: folders[at].disk_bytes,
                    files: folders[at].files,
                })
                .collect(),
            largest_files: self
                .largest
                .into_iter()
                .map(|(at, file)| FileUsage {
                    path: relative(&folders, at).join(&file.name),
                    disk_bytes: file.disk_bytes,
                    apparent_bytes: file.apparent_bytes,
                })
                .collect(),
            unreadable: self.unreadable,
            other_filesystems: self.other_filesystems,
            folders,
        }
    }
}

/// The path of folder `at` relative to the source.
fn relative(folders: &[Folder], mut at: usize) -> PathBuf {
    let mut names: Vec<&OsStr> = Vec::new();
    while at > 0 {
        names.push(&folders[at].name);
        at = folders[at].parent;
    }
    names.into_iter().rev().collect()
}

impl Usage {
    /// The folders down to `depth`. Under each one at most `top`, largest
    /// first; below the first level only those with 1% of the total or more.
    pub fn tree(&self, depth: usize, top: usize) -> Tree {
        let mut tree = Tree {
            own_bytes: self.folders[0].own_bytes,
            ..Tree::default()
        };
        if depth == 0 {
            return tree;
        }
        let (shown, smaller) = self.shown(0, top, 0);
        tree.smaller = smaller;
        let floor = self.totals.disk_bytes.div_ceil(100).max(1);
        let mut stack: Vec<(usize, usize)> = shown.into_iter().rev().map(|at| (at, 1)).collect();
        while let Some((at, level)) = stack.pop() {
            let folder = &self.folders[at];
            let mut smaller = None;
            if level < depth {
                let (shown, rest) = self.shown(at, top, floor);
                smaller = Some(rest);
                stack.extend(shown.into_iter().rev().map(|child| (child, level + 1)));
            }
            tree.rows.push(TreeRow {
                path: relative(&self.folders, at),
                depth: level,
                disk_bytes: folder.disk_bytes,
                own_bytes: folder.own_bytes,
                files: folder.files,
                smaller,
            });
        }
        tree
    }

    /// The subfolders of `at` to show, and the sum of the others.
    fn shown(&self, at: usize, top: usize, floor: u64) -> (Vec<usize>, Smaller) {
        let mut children: Vec<usize> = self.folders[at].children.clone().collect();
        children.sort_by_key(|&child| std::cmp::Reverse(self.folders[child].disk_bytes));
        let shown = children
            .iter()
            .take(top)
            .take_while(|&&child| self.folders[child].disk_bytes >= floor)
            .count();
        let rest = children.split_off(shown);
        let smaller = Smaller {
            folders: rest.len() as u64,
            disk_bytes: rest
                .iter()
                .map(|&child| self.folders[child].disk_bytes)
                .fold(0, u64::saturating_add),
        };
        (children, smaller)
    }
}
