//! Walk the source folder: which files are candidates, which entries are
//! left alone and why (spec §7.2). Never follows symlinks.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use globset::{GlobSet, GlobSetBuilder};

use super::OrganizeError;
use super::report::{Skip, SkipReason};
use crate::config::exclude_glob;
use crate::paths::ProtectedPaths;
use crate::plan::{FileStamp, TEMP_PREFIX};

/// How to scan.
#[derive(Debug, Clone, Copy)]
pub struct ScanOptions<'a> {
    /// Walk subfolders.
    pub recursive: bool,
    /// Include dot-files and hidden entries.
    pub include_hidden: bool,
    /// Entry names never scanned.
    pub exclude: &'a GlobSet,
    /// Files modified more recently are `in_use`.
    pub min_age: Duration,
    /// The time `min_age` counts from.
    pub now: SystemTime,
    /// Paths never touched.
    pub protected: &'a ProtectedPaths,
}

/// A candidate file.
#[derive(Debug, Clone)]
pub struct ScannedFile {
    /// Absolute path.
    pub path: PathBuf,
    /// lstat metadata.
    pub meta: std::fs::Metadata,
    /// Size and mtime for the plan.
    pub stamp: FileStamp,
}

/// A walked subfolder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScannedDir {
    /// Absolute path.
    pub path: PathBuf,
    /// Every entry it holds, hidden and excluded ones included.
    pub entries: usize,
}

/// Result of a scan.
#[derive(Debug, Clone, Default)]
pub struct ScanResult {
    /// Candidate files, sorted by path bytes.
    pub files: Vec<ScannedFile>,
    /// Walked subfolders (never the root), sorted by path bytes.
    pub dirs: Vec<ScannedDir>,
    /// Entries left alone, with why.
    pub skipped: Vec<Skip>,
}

/// Names that make a folder a project or repository.
pub(crate) const MARKERS: [&str; 11] = [
    ".git",
    ".hg",
    ".svn",
    "Cargo.toml",
    "package.json",
    "pyproject.toml",
    "go.mod",
    "pom.xml",
    "build.gradle",
    "CMakeLists.txt",
    "Makefile",
];

/// Folder name suffixes of bundles that must stay whole.
pub(crate) const BUNDLE_SUFFIXES: [&str; 5] = [
    ".app",
    ".bundle",
    ".framework",
    ".photoslibrary",
    ".lrlibrary",
];

/// Extensions of files still being downloaded or written.
const IN_PROGRESS: [&str; 7] = [
    "part",
    "crdownload",
    "download",
    "partial",
    "opdownload",
    "!ut",
    "tmp",
];

/// Compile `exclude` globs (case-insensitive, matched against entry names).
/// The error names the offending glob.
pub fn build_exclude(globs: &[String]) -> Result<GlobSet, (String, globset::Error)> {
    let mut builder = GlobSetBuilder::new();
    for glob in globs {
        builder.add(exclude_glob(glob).map_err(|e| (glob.clone(), e))?);
    }
    builder.build().map_err(|e| (globs.join(", "), e))
}

/// Refuse a source that is a project or lies inside one: moving its files
/// would break the project. The search stops at home (where dotfiles are
/// often a repository), at system folders and at the temp folder.
pub(crate) fn refuse_project(
    source: &Path,
    protected: &ProtectedPaths,
) -> Result<(), OrganizeError> {
    let marker = root_project_marker(source).map_err(|e| OrganizeError::Io {
        path: source.to_path_buf(),
        source: e,
    })?;
    if let Some(marker) = marker {
        return Err(OrganizeError::RootIsProject { marker });
    }
    for dir in source
        .ancestors()
        .take_while(|dir| !protected.is_shared_root(dir))
    {
        let bundle = dir
            .file_name()
            .filter(|name| is_bundle(name))
            .map(|name| name.to_string_lossy().into_owned());
        // A folder above that cannot be listed says nothing.
        let marker = bundle.or_else(|| root_project_marker(dir).ok().flatten());
        if let Some(marker) = marker {
            return Err(OrganizeError::InsideProject {
                project: dir.to_path_buf(),
                marker,
            });
        }
    }
    Ok(())
}

/// The first project marker directly inside `root`, if any.
pub fn root_project_marker(root: &Path) -> io::Result<Option<String>> {
    let names = list_names(root)?;
    Ok(project_marker(&names))
}

pub(crate) fn list_names(dir: &Path) -> io::Result<Vec<OsString>> {
    std::fs::read_dir(dir)?
        .map(|entry| entry.map(|e| e.file_name()))
        .collect()
}

pub(crate) fn project_marker(names: &[OsString]) -> Option<String> {
    MARKERS
        .iter()
        .find(|m| names.iter().any(|n| n == OsStr::new(m)))
        .map(|m| (*m).to_owned())
        .or_else(|| {
            names
                .iter()
                .filter_map(|n| n.to_str())
                .find(|n| n.len() > 4 && n.to_ascii_lowercase().ends_with(".sln"))
                .map(str::to_owned)
        })
}

pub(crate) fn is_bundle(name: &OsStr) -> bool {
    let lower = name.to_string_lossy().to_lowercase();
    BUNDLE_SUFFIXES
        .iter()
        .any(|s| lower.len() > s.len() && lower.ends_with(s))
}

/// Whether a folder name taken from a file name (a capture, `{stem}`,
/// `{ext}`, an assignment) would create a folder that breaks later runs:
/// hidden, `~`, temp-like, a project marker (case-insensitive, `.sln` included)
/// or a bundle. Checked on the sanitized segment.
pub(crate) fn unsafe_name(segment: &str) -> bool {
    segment.starts_with('.')
        || segment == "~"
        || segment.starts_with(TEMP_PREFIX)
        || MARKERS.iter().any(|m| m.eq_ignore_ascii_case(segment))
        || (segment.len() > 4
            && segment
                .get(segment.len() - 4..)
                .is_some_and(|tail| tail.eq_ignore_ascii_case(".sln")))
        || is_bundle(OsStr::new(segment))
}

fn has_in_progress_extension(name: &OsStr) -> bool {
    Path::new(name)
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .is_some_and(|e| IN_PROGRESS.contains(&e.as_str()))
}

#[cfg(windows)]
fn has_hidden_attribute(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    meta.file_attributes() & 0x2 != 0
}

#[cfg(not(windows))]
fn has_hidden_attribute(_meta: &std::fs::Metadata) -> bool {
    false
}

/// Walk `root`. Only an error reading the root itself fails the scan.
pub fn scan(root: &Path, opts: &ScanOptions<'_>) -> io::Result<ScanResult> {
    let mut result = ScanResult::default();
    let root_names = list_names(root)?;
    let mut stack: Vec<(PathBuf, Vec<OsString>, bool)> =
        vec![(root.to_path_buf(), root_names, true)];
    while let Some((dir, names, is_root)) = stack.pop() {
        if !is_root {
            result.dirs.push(ScannedDir {
                path: dir.clone(),
                entries: names.len(),
            });
        }
        // Lowercased names, for the "sibling .part file" rule.
        let lower: HashSet<String> = names
            .iter()
            .map(|n| n.to_string_lossy().to_lowercase())
            .collect();
        for name in &names {
            let path = dir.join(name);
            if let Some(next) = visit(&path, name, is_root, &lower, opts, &mut result) {
                stack.push(next);
            }
        }
    }
    result
        .files
        .sort_by(|a, b| a.path.as_os_str().cmp(b.path.as_os_str()));
    result
        .dirs
        .sort_by(|a, b| a.path.as_os_str().cmp(b.path.as_os_str()));
    Ok(result)
}

/// Classify one entry; returns a folder to walk next.
fn visit(
    path: &Path,
    name: &OsStr,
    in_root: bool,
    siblings: &HashSet<String>,
    opts: &ScanOptions<'_>,
    result: &mut ScanResult,
) -> Option<(PathBuf, Vec<OsString>, bool)> {
    let skip = |result: &mut ScanResult, reason| {
        result.skipped.push(Skip {
            path: path.to_path_buf(),
            reason,
        });
    };
    let text = name.to_string_lossy();
    if text.starts_with(TEMP_PREFIX) || opts.exclude.is_match(name) {
        return None;
    }
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(_) => {
            if opts.include_hidden || !text.starts_with('.') {
                skip(result, SkipReason::Unreadable);
            }
            return None;
        }
    };
    if !opts.include_hidden && (text.starts_with('.') || has_hidden_attribute(&meta)) {
        return None;
    }
    if opts.protected.is_protected(path) {
        skip(result, SkipReason::OpaqueDir);
        return None;
    }
    let kind = meta.file_type();
    if kind.is_dir() {
        if in_root && !opts.recursive {
            skip(result, SkipReason::Directory);
            return None;
        }
        if is_bundle(name) {
            skip(result, SkipReason::OpaqueDir);
            return None;
        }
        let names = match list_names(path) {
            Ok(names) => names,
            Err(_) => {
                skip(result, SkipReason::Unreadable);
                return None;
            }
        };
        if project_marker(&names).is_some() {
            skip(result, SkipReason::OpaqueDir);
            return None;
        }
        return Some((path.to_path_buf(), names, false));
    }
    if !kind.is_file() {
        skip(result, SkipReason::NotARegularFile);
        return None;
    }
    let lower = text.to_lowercase();
    let partner = IN_PROGRESS
        .iter()
        .any(|ext| siblings.contains(&format!("{lower}.{ext}")));
    let recent = meta
        .modified()
        .map(|m| {
            opts.now
                .duration_since(m)
                .map_or(true, |age| age < opts.min_age)
        })
        .unwrap_or(false);
    if has_in_progress_extension(name) || partner || recent {
        skip(result, SkipReason::InUse);
        return None;
    }
    match FileStamp::from_metadata(&meta) {
        Ok(stamp) => result.files.push(ScannedFile {
            path: path.to_path_buf(),
            meta,
            stamp,
        }),
        Err(_) => skip(result, SkipReason::Unreadable),
    }
    None
}
