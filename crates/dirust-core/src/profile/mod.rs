//! `dirust scan`: a compact profile of a folder (M2b spec §5), so an agent
//! learns what is in it without a file-by-file listing. Read-only. The core
//! returns full aggregates; the CLI applies caps and the byte budget.

use std::collections::{BTreeMap, HashMap};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime};

use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use rayon::prelude::*;
use serde::Serialize;

use crate::classify::{Category, category_of, extension_lower};
use crate::fsops::{EntryKind, FileSystem};
use crate::organize::date::{DateSource, effective_date};
use crate::organize::planner::{DirError, resolve_dir};
use crate::organize::report::SkipReason;
use crate::organize::scan::{
    ScanOptions, ScannedFile, build_exclude, is_bundle, list_names, project_marker,
    root_project_marker, scan,
};
use crate::organize::{DateFn, OrganizeError};
use crate::paths::ProtectedPaths;
use crate::pins::Pins;

mod shape;

pub use shape::{
    ExtCount, ShapeGroup, ValueCount, WordValues, group_shapes, group_shapes_counting,
};

/// What to profile.
#[derive(Debug, Clone)]
pub struct ProfileRequest {
    /// The folder.
    pub source: PathBuf,
    /// Walk subfolders.
    pub recursive: bool,
    /// Include hidden entries.
    pub include_hidden: bool,
    /// Entry-name globs never scanned.
    pub exclude: Vec<String>,
    /// Files modified more recently are `in_use`.
    pub min_age: Duration,
    /// Paths never touched.
    pub protected: ProtectedPaths,
    /// Hand placements, counted in `totals.hand_placed`.
    pub pins: Pins,
}

/// Totals.
#[derive(Serialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct ProfileTotals {
    /// Candidate files.
    pub files: usize,
    /// Their total size.
    pub bytes: u64,
    /// Direct subfolders listed.
    pub subfolders: usize,
    /// Files placed by hand earlier.
    pub hand_placed: usize,
}

/// Files and bytes of one category.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct CategoryCount {
    /// The category.
    pub category: Category,
    /// Files.
    pub files: usize,
    /// Bytes.
    pub bytes: u64,
}

/// Files dated in one year.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct YearCount {
    /// The year of the effective date.
    pub year: i16,
    /// Files.
    pub files: usize,
}

/// A direct subfolder of the source.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct SubfolderCount {
    /// Its name (lossy for non-UTF-8 names).
    pub path: String,
    /// Files inside (nested too with `-R`); `None` for opaque or unreadable
    /// folders.
    pub files: Option<usize>,
    /// A project, bundle or protected folder: never organized.
    pub opaque: bool,
}

/// Full aggregates of a folder.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct FolderProfile {
    /// The resolved folder.
    #[serde(with = "crate::pathcodec::serde_path")]
    pub source: PathBuf,
    /// Whether subfolders were walked.
    pub recursive: bool,
    /// Totals.
    pub totals: ProfileTotals,
    /// All 8 categories, in `Category::ALL` order.
    pub categories: Vec<CategoryCount>,
    /// Extensions, most files first, then by name.
    pub extensions: Vec<ExtCount>,
    /// Years, newest first.
    pub years: Vec<YearCount>,
    /// Files without an effective date.
    pub no_date: usize,
    /// Where dates came from.
    pub date_sources: BTreeMap<DateSource, usize>,
    /// Name shapes, most files first.
    pub shapes: Vec<ShapeGroup>,
    /// Files whose names are not valid UTF-8 (not in any shape).
    pub non_utf8_names: usize,
    /// Direct subfolders: most files first, unknown counts last, then by name.
    pub subfolders: Vec<SubfolderCount>,
    /// Entries left alone, by reason (subfolders are listed apart).
    pub skipped: BTreeMap<SkipReason, usize>,
}

/// Profile a folder with the real clock, time zone and metadata.
pub fn profile_folder(
    req: &ProfileRequest,
    fs: &dyn FileSystem,
) -> Result<FolderProfile, OrganizeError> {
    let tz = TimeZone::system();
    let now = Timestamp::now();
    let dates = |file: &ScannedFile, category: Category| effective_date(file, category, &tz, now);
    profile_folder_with(req, fs, SystemTime::now(), &dates)
}

/// Profile a folder with an explicit clock and date source.
pub fn profile_folder_with(
    req: &ProfileRequest,
    fs: &dyn FileSystem,
    now: SystemTime,
    dates: &DateFn<'_>,
) -> Result<FolderProfile, OrganizeError> {
    let source = resolve_dir(fs, &req.source).map_err(|e| match e {
        DirError::Missing => OrganizeError::SourceNotFound(req.source.clone()),
        DirError::NotADir => OrganizeError::SourceNotADirectory(req.source.clone()),
        DirError::Io(source) => OrganizeError::Io {
            path: req.source.clone(),
            source,
        },
    })?;
    if req.protected.is_protected_container(&source) {
        return Err(OrganizeError::ProtectedRoot(source));
    }
    let io_err = |source_err| OrganizeError::Io {
        path: source.clone(),
        source: source_err,
    };
    if let Some(marker) = root_project_marker(&source).map_err(io_err)? {
        return Err(OrganizeError::RootIsProject { marker });
    }
    let exclude =
        build_exclude(&req.exclude).map_err(|(glob, e)| OrganizeError::InvalidExclude {
            glob,
            reason: e.to_string(),
        })?;
    let scanned = scan(
        &source,
        &ScanOptions {
            recursive: req.recursive,
            include_hidden: req.include_hidden,
            exclude: &exclude,
            min_age: req.min_age,
            now,
            protected: &req.protected,
        },
    )
    .map_err(io_err)?;

    let found: Vec<(Category, Option<(Date, DateSource)>)> = scanned
        .files
        .par_iter()
        .map(|file| {
            let category = file.path.file_name().map_or(Category::Other, category_of);
            (category, dates(file, category))
        })
        .collect();

    let mut totals = ProfileTotals::default();
    let mut categories: HashMap<Category, (usize, u64)> = HashMap::new();
    let mut extensions: HashMap<String, usize> = HashMap::new();
    let mut years: BTreeMap<i16, usize> = BTreeMap::new();
    let mut no_date = 0;
    let mut date_sources: BTreeMap<DateSource, usize> = BTreeMap::new();
    let mut non_utf8_names = 0;
    let mut names: Vec<&str> = Vec::with_capacity(scanned.files.len());
    for (file, (category, date)) in scanned.files.iter().zip(&found) {
        let size = file.stamp.size;
        totals.files += 1;
        totals.bytes = totals.bytes.saturating_add(size);
        if req.pins.is_hand_placed(&file.path, file.stamp) {
            totals.hand_placed += 1;
        }
        let entry = categories.entry(*category).or_default();
        entry.0 += 1;
        entry.1 = entry.1.saturating_add(size);
        let name = file.path.file_name().unwrap_or_default();
        *extensions
            .entry(extension_lower(name).unwrap_or_default())
            .or_default() += 1;
        match date {
            Some((d, source)) => {
                *years.entry(d.year()).or_default() += 1;
                *date_sources.entry(*source).or_default() += 1;
            }
            None => no_date += 1,
        }
        match name.to_str() {
            Some(text) => names.push(text),
            None => non_utf8_names += 1,
        }
    }
    // Scan order is path order; shapes want examples in name order.
    names.sort_unstable();

    let mut extensions: Vec<ExtCount> = extensions
        .into_iter()
        .map(|(ext, files)| ExtCount { ext, files })
        .collect();
    extensions.sort_by(|a, b| b.files.cmp(&a.files).then_with(|| a.ext.cmp(&b.ext)));

    let subfolders = subfolders(req, fs, &source, &scanned);
    totals.subfolders = subfolders.len();
    let mut skipped: BTreeMap<SkipReason, usize> = BTreeMap::new();
    for s in &scanned.skipped {
        if s.reason != SkipReason::Directory {
            *skipped.entry(s.reason).or_default() += 1;
        }
    }

    Ok(FolderProfile {
        source,
        recursive: req.recursive,
        totals,
        categories: Category::ALL
            .into_iter()
            .map(|category| {
                let (files, bytes) = categories.get(&category).copied().unwrap_or_default();
                CategoryCount {
                    category,
                    files,
                    bytes,
                }
            })
            .collect(),
        extensions,
        years: years
            .into_iter()
            .rev()
            .map(|(year, files)| YearCount { year, files })
            .collect(),
        no_date,
        date_sources,
        shapes: group_shapes(names.into_iter()),
        non_utf8_names,
        subfolders,
        skipped,
    })
}

/// The first component of `path` below `base`.
fn top_level<'p>(path: &'p Path, base: &Path) -> Option<&'p std::ffi::OsStr> {
    match path.strip_prefix(base).ok()?.components().next()? {
        Component::Normal(name) => Some(name),
        _ => None,
    }
}

/// Direct subfolders with their file counts.
fn subfolders(
    req: &ProfileRequest,
    fs: &dyn FileSystem,
    source: &Path,
    scanned: &crate::organize::scan::ScanResult,
) -> Vec<SubfolderCount> {
    let mut out: Vec<SubfolderCount> = Vec::new();
    // Walked subfolders (with -R): count every nested candidate file.
    if req.recursive {
        let mut counts: HashMap<&std::ffi::OsStr, usize> = HashMap::new();
        for dir in &scanned.dirs {
            if dir.path.parent() == Some(source)
                && let Some(name) = top_level(&dir.path, source)
            {
                counts.entry(name).or_default();
            }
        }
        for file in &scanned.files {
            if let Some(name) = top_level(&file.path, source)
                && let Some(n) = counts.get_mut(name)
            {
                *n += 1;
            }
        }
        out.extend(counts.into_iter().map(|(name, files)| SubfolderCount {
            path: name.to_string_lossy().into_owned(),
            files: Some(files),
            opaque: false,
        }));
    }
    // Folders the scan left alone (without -R every one; with -R the opaque
    // and unreadable ones).
    for skip in &scanned.skipped {
        if skip.path.parent() != Some(source)
            || !matches!(fs.entry(&skip.path), Ok((EntryKind::Dir, _)))
        {
            continue;
        }
        let Some(name) = skip.path.file_name() else {
            continue;
        };
        let (files, opaque) = match skip.reason {
            SkipReason::OpaqueDir => (None, true),
            SkipReason::Directory => match list_names(&skip.path) {
                Ok(names) if project_marker(&names).is_some() || is_bundle(name) => (None, true),
                Ok(_) if req.protected.is_protected(&skip.path) => (None, true),
                Ok(_) => (count_files(&skip.path, req.include_hidden), false),
                Err(_) => (None, false),
            },
            _ => (None, false),
        };
        out.push(SubfolderCount {
            path: name.to_string_lossy().into_owned(),
            files,
            opaque,
        });
    }
    out.sort_by(|a, b| {
        let key =
            |s: &SubfolderCount| std::cmp::Reverse(s.files.map(|n| n as u128 + 1).unwrap_or(0));
        key(a).cmp(&key(b)).then_with(|| a.path.cmp(&b.path))
    });
    out
}

/// Regular files directly in `dir`, from the directory entries' types.
fn count_files(dir: &Path, include_hidden: bool) -> Option<usize> {
    let entries = std::fs::read_dir(dir).ok()?;
    let mut n = 0;
    for entry in entries {
        let entry = entry.ok()?;
        let hidden = entry.file_name().to_string_lossy().starts_with('.');
        if (include_hidden || !hidden) && entry.file_type().ok()?.is_file() {
            n += 1;
        }
    }
    Some(n)
}
