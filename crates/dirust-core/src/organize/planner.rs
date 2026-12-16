//! The organize planner (spec §7.4–7.5): already-placed detection, target
//! folders with spelling reuse, collisions and duplicates. Free of side
//! effects: it only reads the filesystem.

use std::collections::{BTreeMap, HashMap};
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use jiff::civil::Date;
use rayon::prelude::*;

use super::date::DateSource;
use super::report::{
    FOLDER_EXAMPLES, FolderSummary, PlanReport, Renamed, Skip, SkipReason, SourceSummary,
};
use super::scan::{ScanOptions, ScannedFile, build_exclude, root_project_marker, scan};
use super::{DateFn, OrganizeError, OrganizeRequest};
use crate::classify::{Category, category_of, extension_lower};
use crate::fsops::{EntryKind, FileSystem};
use crate::names::{folder_key, folder_key_os};
use crate::paths::is_within;
use crate::plan::{Action, OperationKind, PLAN_FORMAT_VERSION, Plan};
use crate::template::pattern::{PathPattern, RenderCtx, RenderError};
use crate::template::{Fallback, Template};

/// Longest file name most filesystems accept, in bytes.
const MAX_NAME_BYTES: usize = 255;

pub(super) fn plan(
    req: &OrganizeRequest,
    fs: &dyn FileSystem,
    now: SystemTime,
    dates: &DateFn<'_>,
) -> Result<(Plan, PlanReport), OrganizeError> {
    let source = resolve_dir(fs, &req.source).map_err(|e| match e {
        DirError::Missing => OrganizeError::SourceNotFound(req.source.clone()),
        DirError::NotADir => OrganizeError::SourceNotADirectory(req.source.clone()),
        DirError::Io(source) => OrganizeError::Io {
            path: req.source.clone(),
            source,
        },
    })?;
    let dest = resolve_dir(fs, &req.dest).map_err(|e| match e {
        DirError::Missing | DirError::NotADir => OrganizeError::DestNotFound(req.dest.clone()),
        DirError::Io(source) => OrganizeError::Io {
            path: req.dest.clone(),
            source,
        },
    })?;
    let io_err = |path: &Path| {
        let path = path.to_path_buf();
        move |source| OrganizeError::Io { path, source }
    };
    if let Some(marker) = root_project_marker(&source).map_err(io_err(&source))? {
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
    .map_err(io_err(&source))?;

    let mut planner = Planner::new(req, fs, &source, &dest);
    planner.skipped.extend(scanned.skipped.iter().cloned());

    let jobs: Vec<Job<'_>> = scanned
        .files
        .iter()
        .filter_map(|file| planner.classify(file))
        .collect();
    let found: Vec<Option<(Date, DateSource)>> = jobs
        .par_iter()
        .map(|job| {
            job.pattern
                .has_date()
                .then(|| dates(job.file, job.category))
                .flatten()
        })
        .collect();
    for (job, date) in jobs.iter().zip(found) {
        planner.place(job, date);
    }
    Ok(planner.finish())
}

enum DirError {
    Missing,
    NotADir,
    Io(io::Error),
}

fn resolve_dir(fs: &dyn FileSystem, path: &Path) -> Result<PathBuf, DirError> {
    let resolved = fs.canonicalize(path).map_err(|e| {
        if e.kind() == io::ErrorKind::NotFound {
            DirError::Missing
        } else {
            DirError::Io(e)
        }
    })?;
    match fs.entry(&resolved) {
        Ok((EntryKind::Dir, _)) => Ok(resolved),
        Ok(_) => Err(DirError::NotADir),
        Err(e) => Err(DirError::Io(e)),
    }
}

/// A file that needs a target.
struct Job<'a> {
    file: &'a ScannedFile,
    category: Category,
    pattern: &'a PathPattern,
    /// From the fallback path.
    fallback: bool,
}

/// Names in one directory, grouped by folder key.
type Listing = HashMap<String, Vec<OsString>>;

/// A move already in the plan.
struct Planned {
    source: PathBuf,
    size: u64,
}

#[derive(Default)]
struct FolderAcc {
    files: usize,
    bytes: u64,
    new: bool,
    special: bool,
    examples: Vec<String>,
}

struct Planner<'a> {
    req: &'a OrganizeRequest,
    template: &'a Template,
    fs: &'a dyn FileSystem,
    source: &'a Path,
    dest: &'a Path,
    listings: HashMap<PathBuf, Option<Listing>>,
    /// Folders the plan creates: parent → key → name.
    new_dirs: HashMap<PathBuf, HashMap<String, OsString>>,
    create_order: Vec<PathBuf>,
    /// Planned targets: folder → key → move.
    targets: HashMap<PathBuf, HashMap<String, Planned>>,
    moves: Vec<Action>,
    hashes: HashMap<PathBuf, blake3::Hash>,
    skipped: Vec<Skip>,
    already_placed: usize,
    folders: BTreeMap<PathBuf, FolderAcc>,
    sources: BTreeMap<PathBuf, usize>,
    date_sources: BTreeMap<DateSource, usize>,
    no_rule_extensions: BTreeMap<String, usize>,
    renamed: Vec<Renamed>,
}

/// A target folder: where it is, the levels to create, and whether the
/// folder itself is new.
struct Folder {
    path: PathBuf,
    create: Vec<(PathBuf, String, OsString)>,
    new: bool,
}

impl<'a> Planner<'a> {
    fn new(
        req: &'a OrganizeRequest,
        fs: &'a dyn FileSystem,
        source: &'a Path,
        dest: &'a Path,
    ) -> Planner<'a> {
        Planner {
            req,
            template: &req.template,
            fs,
            source,
            dest,
            listings: HashMap::new(),
            new_dirs: HashMap::new(),
            create_order: Vec::new(),
            targets: HashMap::new(),
            moves: Vec::new(),
            hashes: HashMap::new(),
            skipped: Vec::new(),
            already_placed: 0,
            folders: BTreeMap::new(),
            sources: BTreeMap::new(),
            date_sources: BTreeMap::new(),
            no_rule_extensions: BTreeMap::new(),
            renamed: Vec::new(),
        }
    }

    fn skip(&mut self, path: &Path, reason: SkipReason) {
        self.skipped.push(Skip {
            path: path.to_path_buf(),
            reason,
        });
    }

    fn ctx<'f>(
        &'a self,
        file: &'f ScannedFile,
        category: Category,
        ext: Option<&'f str>,
    ) -> RenderCtx<'f>
    where
        'a: 'f,
    {
        RenderCtx {
            date: None,
            category,
            lang: self.req.lang,
            ext,
            stem: stem_of(file),
            vars: &self.req.vars,
        }
    }

    /// Pick the rule; detect already-placed files. `None` when the file
    /// needs no further work (placed or skipped).
    fn classify<'f>(&mut self, file: &'f ScannedFile) -> Option<Job<'f>>
    where
        'a: 'f,
    {
        let name = file.path.file_name()?;
        let category = category_of(name);
        let size = file.stamp.size;
        let template: &'f Template = self.template;
        let (pattern, fallback) = match template
            .rules
            .iter()
            .find(|r| r.matcher.matches(name, category, size))
        {
            Some(rule) => (&rule.path, false),
            None => match &template.fallback {
                Fallback::Path(pattern) => (pattern, true),
                Fallback::Skip => {
                    let ext = extension_lower(name).unwrap_or_default();
                    *self.no_rule_extensions.entry(ext).or_default() += 1;
                    self.skip(&file.path, SkipReason::NoRule);
                    return None;
                }
            },
        };
        if pattern.uses_name() && name.to_str().is_none() {
            self.skip(&file.path, SkipReason::InvalidName);
            return None;
        }
        let parent = file.path.parent()?;
        if is_within(parent, self.dest) {
            let segments = relative_segments(parent, self.dest);
            let ext = extension_lower(name);
            let ctx = self.ctx(file, category, ext.as_deref());
            if pattern.matches_shape(&segments, &ctx) {
                self.already_placed += 1;
                return None;
            }
        }
        Some(Job {
            file,
            category,
            pattern,
            fallback,
        })
    }

    fn place(&mut self, job: &Job<'_>, date: Option<(Date, DateSource)>) {
        let file = job.file;
        let date_source = if job.pattern.has_date() {
            match date {
                Some((_, source)) => Some(source),
                None => {
                    self.skip(&file.path, SkipReason::NoDate);
                    return;
                }
            }
        } else {
            None
        };
        let Some(name) = file.path.file_name() else {
            return;
        };
        let ext = extension_lower(name);
        let mut ctx = self.ctx(file, job.category, ext.as_deref());
        ctx.date = date.map(|(d, _)| d);
        let (segments, changed) = match job.pattern.render_checked(&ctx) {
            Ok(rendered) => rendered,
            Err(RenderError::MissingName) => return self.skip(&file.path, SkipReason::InvalidName),
            Err(RenderError::MissingDate) => return self.skip(&file.path, SkipReason::NoDate),
            // Unreachable when vars come from `resolve_vars`.
            Err(RenderError::MissingVariable(_)) => {
                return self.skip(&file.path, SkipReason::NoRule);
            }
        };
        let folder = match self.resolve_folder(&segments) {
            Ok(folder) => folder,
            Err(reason) => return self.skip(&file.path, reason),
        };
        if file.path.parent() == Some(folder.path.as_path()) {
            self.already_placed += 1;
            return;
        }
        let (target, renamed) = match self.choose_target(file, name, &folder) {
            Ok(choice) => choice,
            Err(reason) => return self.skip(&file.path, reason),
        };
        if path_too_long(&target) {
            return self.skip(&file.path, SkipReason::PathTooLong);
        }
        self.commit(job, folder, target, renamed, changed, date_source);
    }

    fn listing(&mut self, dir: &Path) -> Option<&Listing> {
        if !self.listings.contains_key(dir) {
            let listing = std::fs::read_dir(dir).ok().and_then(|entries| {
                let mut map: Listing = HashMap::new();
                for entry in entries {
                    let name = entry.ok()?.file_name();
                    map.entry(folder_key_os(&name)).or_default().push(name);
                }
                Some(map)
            });
            self.listings.insert(dir.to_path_buf(), listing);
        }
        self.listings.get(dir).and_then(Option::as_ref)
    }

    fn resolve_folder(&mut self, segments: &[String]) -> Result<Folder, SkipReason> {
        let mut path = self.dest.to_path_buf();
        let mut new = false;
        let mut create = Vec::new();
        for segment in segments {
            let key = folder_key(segment);
            if let Some(name) = self.new_dirs.get(&path).and_then(|m| m.get(&key)) {
                path.push(name);
                new = true;
                continue;
            }
            if !new {
                let listing = self.listing(&path).ok_or(SkipReason::Unreadable)?;
                if let Some(names) = listing.get(&key) {
                    let chosen = names
                        .iter()
                        .find(|n| n.as_os_str() == OsStr::new(segment))
                        .or_else(|| {
                            names
                                .iter()
                                .min_by(|a, b| a.as_encoded_bytes().cmp(b.as_encoded_bytes()))
                        })
                        .cloned()
                        .ok_or(SkipReason::Unreadable)?;
                    let candidate = path.join(&chosen);
                    match self.fs.entry(&candidate) {
                        Ok((EntryKind::Dir, _)) => {
                            path = candidate;
                            continue;
                        }
                        Ok(_) => return Err(SkipReason::TargetDirBlocked),
                        Err(_) => return Err(SkipReason::Unreadable),
                    }
                }
            }
            create.push((path.clone(), key, OsString::from(segment)));
            path.push(segment);
            new = true;
        }
        Ok(Folder { path, create, new })
    }

    fn same_content(&mut self, source: &Path, other: &Path) -> Result<bool, SkipReason> {
        let source_hash = match self.hashes.get(source) {
            Some(hash) => *hash,
            None => {
                let hash = self
                    .fs
                    .hash_file(source)
                    .map_err(|_| SkipReason::Unreadable)?;
                self.hashes.insert(source.to_path_buf(), hash);
                hash
            }
        };
        let other_hash = match self.hashes.get(other) {
            Some(hash) => *hash,
            None => self
                .fs
                .hash_file(other)
                .map_err(|_| SkipReason::Unreadable)?,
        };
        Ok(source_hash == other_hash)
    }

    /// The target path, and whether it got a ` (n)` suffix.
    fn choose_target(
        &mut self,
        file: &ScannedFile,
        name: &OsStr,
        folder: &Folder,
    ) -> Result<(PathBuf, bool), SkipReason> {
        let key = folder_key_os(name);
        let disk: Listing = if folder.new {
            Listing::new()
        } else {
            self.listing(&folder.path)
                .cloned()
                .ok_or(SkipReason::Unreadable)?
        };
        let planned_keys: Vec<String> = self
            .targets
            .get(&folder.path)
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();
        let taken = |k: &str| disk.contains_key(k) || planned_keys.iter().any(|p| p == k);
        if !taken(&key) {
            return Ok((folder.path.join(name), false));
        }

        let (stem, ext) = split_name(name);
        let stem_key = folder_key_os(&stem);
        let ext_key = ext.as_deref().map(folder_key_os).unwrap_or_default();
        let in_family = |k: &str| k == key || is_suffixed(k, &stem_key, &ext_key);

        let mut family: Vec<&OsString> = disk
            .iter()
            .filter(|(k, _)| in_family(k))
            .flat_map(|(_, names)| names)
            .collect();
        family.sort_by(|a, b| a.as_encoded_bytes().cmp(b.as_encoded_bytes()));
        for candidate in family {
            let path = folder.path.join(candidate);
            match self.fs.entry(&path) {
                Ok((EntryKind::File, stamp)) if stamp.size == file.stamp.size => {
                    if self.same_content(&file.path, &path)? {
                        return Err(SkipReason::DuplicateAtDestination);
                    }
                }
                Ok(_) => {}
                Err(_) => return Err(SkipReason::Unreadable),
            }
        }
        let planned_sources: Vec<(PathBuf, u64)> = self
            .targets
            .get(&folder.path)
            .map(|m| {
                m.iter()
                    .filter(|(k, _)| in_family(k))
                    .map(|(_, p)| (p.source.clone(), p.size))
                    .collect()
            })
            .unwrap_or_default();
        for (other, size) in planned_sources {
            if size == file.stamp.size && self.same_content(&file.path, &other)? {
                return Err(SkipReason::DuplicateInSource);
            }
        }

        let (Some(stem), Some(ext)) = (stem.to_str(), ext.as_deref().map(OsStr::to_str)) else {
            return Err(SkipReason::InvalidName);
        };
        let ext = match (ext, name.to_str()) {
            (Some(ext), _) => ext,
            (None, Some(_)) => "",
            (None, None) => return Err(SkipReason::InvalidName),
        };
        for n in 1u64.. {
            let candidate = format!("{stem} ({n}){ext}");
            if candidate.len() > MAX_NAME_BYTES {
                return Err(SkipReason::PathTooLong);
            }
            if !taken(&folder_key(&candidate)) {
                return Ok((folder.path.join(candidate), true));
            }
        }
        Err(SkipReason::PathTooLong)
    }

    fn commit(
        &mut self,
        job: &Job<'_>,
        folder: Folder,
        target: PathBuf,
        renamed: bool,
        changed: bool,
        date_source: Option<DateSource>,
    ) {
        let file = job.file;
        for (parent, key, name) in folder.create {
            let path = parent.join(&name);
            self.new_dirs.entry(parent).or_default().insert(key, name);
            self.create_order.push(path);
        }
        let target_name = target.file_name().map(folder_key_os).unwrap_or_default();
        self.targets.entry(folder.path.clone()).or_default().insert(
            target_name,
            Planned {
                source: file.path.clone(),
                size: file.stamp.size,
            },
        );
        if renamed {
            self.renamed.push(Renamed {
                from: file.path.clone(),
                to: target.clone(),
            });
        }
        if let Some(source) = date_source {
            *self.date_sources.entry(source).or_default() += 1;
        }
        let rel = folder
            .path
            .strip_prefix(self.dest)
            .map(Path::to_path_buf)
            .unwrap_or_default();
        let acc = self.folders.entry(rel).or_default();
        acc.files += 1;
        acc.bytes = acc.bytes.saturating_add(file.stamp.size);
        acc.new |= folder.new;
        acc.special |= job.fallback || changed;
        let example = target
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let at = acc.examples.partition_point(|e| *e < example);
        if at < FOLDER_EXAMPLES {
            acc.examples.insert(at, example);
            acc.examples.truncate(FOLDER_EXAMPLES);
        }
        if self.req.recursive {
            let parent = file
                .path
                .parent()
                .and_then(|p| p.strip_prefix(self.source).ok())
                .map(Path::to_path_buf)
                .unwrap_or_default();
            *self.sources.entry(parent).or_default() += 1;
        }
        self.moves.push(Action::Move {
            from: file.path.clone(),
            to: target,
            stamp: file.stamp,
        });
    }

    fn finish(mut self) -> (Plan, PlanReport) {
        let mut actions: Vec<Action> = self
            .create_order
            .drain(..)
            .map(|path| Action::CreateDir { path })
            .collect();
        actions.append(&mut self.moves);

        let mut folders: Vec<FolderSummary> = std::mem::take(&mut self.folders)
            .into_iter()
            .map(|(path, acc)| FolderSummary {
                path,
                files: acc.files,
                bytes: acc.bytes,
                new: acc.new,
                special: acc.special,
                examples: acc.examples,
            })
            .collect();
        folders.sort_by(|a, b| b.files.cmp(&a.files).then_with(|| a.path.cmp(&b.path)));
        let mut sources: Vec<SourceSummary> = std::mem::take(&mut self.sources)
            .into_iter()
            .map(|(path, files)| SourceSummary { path, files })
            .collect();
        sources.sort_by(|a, b| b.files.cmp(&a.files).then_with(|| a.path.cmp(&b.path)));
        self.skipped.sort_by(|a, b| {
            a.path
                .as_os_str()
                .cmp(b.path.as_os_str())
                .then(a.reason.cmp(&b.reason))
        });

        let plan = Plan {
            format_version: PLAN_FORMAT_VERSION,
            kind: OperationKind::Organize,
            roots: vec![self.source.to_path_buf()],
            dest: Some(self.dest.to_path_buf()),
            undo_of: None,
            actions,
        };
        let report = PlanReport {
            template: self.req.template_label.clone(),
            source: self.source.to_path_buf(),
            dest: self.dest.to_path_buf(),
            recursive: self.req.recursive,
            folder_language: self.req.lang,
            already_placed: self.already_placed,
            folders,
            sources,
            date_sources: self.date_sources,
            skipped: self.skipped,
            no_rule_extensions: self.no_rule_extensions,
            renamed: self.renamed,
            removed_dirs: Vec::new(),
        };
        (plan, report)
    }
}

fn stem_of(file: &ScannedFile) -> Option<&str> {
    file.path.file_stem().and_then(OsStr::to_str)
}

/// Path segments of `dir` below `base` (lossy for non-UTF-8 names).
fn relative_segments(dir: &Path, base: &Path) -> Vec<String> {
    dir.strip_prefix(base)
        .map(|rel| {
            rel.components()
                .filter_map(|c| match c {
                    Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default()
}

/// `a.jpg` → (`a`, `.jpg`); `.bashrc` → (`.bashrc`, none); `x.` → (`x.`, none).
fn split_name(name: &OsStr) -> (OsString, Option<OsString>) {
    let path = Path::new(name);
    match (path.file_stem(), path.extension()) {
        (Some(stem), Some(ext)) if !ext.is_empty() => {
            let mut dotted = OsString::from(".");
            dotted.push(ext);
            (stem.to_os_string(), Some(dotted))
        }
        _ => (name.to_os_string(), None),
    }
}

/// Whether `key` is `{stem_key} ({digits}){ext_key}`.
fn is_suffixed(key: &str, stem_key: &str, ext_key: &str) -> bool {
    key.strip_prefix(stem_key)
        .and_then(|rest| rest.strip_suffix(ext_key))
        .and_then(|rest| rest.strip_prefix(" ("))
        .and_then(|rest| rest.strip_suffix(')'))
        .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
}

#[cfg(windows)]
fn path_too_long(path: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str().encode_wide().count() > 32_000
}

#[cfg(not(windows))]
fn path_too_long(path: &Path) -> bool {
    path.as_os_str().len() > 4096
}
