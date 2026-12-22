//! The organize planner (spec §7.4–7.5): already-placed detection, target
//! folders with spelling reuse, collisions and duplicates. Free of side
//! effects: it only reads the filesystem.

use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use jiff::civil::Date;
use rayon::prelude::*;

use unicode_normalization::UnicodeNormalization;

use super::assign::{AssignIssue, Assignment};
use super::date::DateSource;
use super::report::{
    AssignReport, AssignSkip, FOLDER_EXAMPLES, FolderSummary, Leftover, PlanReport, Renamed, Skip,
    SkipReason, SourceSummary,
};
use super::scan::{
    ScanOptions, ScanResult, ScannedDir, ScannedFile, build_exclude, is_bundle, list_names,
    project_marker, root_project_marker, scan, unsafe_name,
};
use super::{DateFn, OrganizeError, OrganizeRequest};
use crate::classify::{Category, category_of, extension_lower};
use crate::fsops::{EntryKind, FileSystem};
use crate::names::{folder_key, folder_key_os};
use crate::paths::is_within;
use crate::plan::{Action, OperationKind, PLAN_FORMAT_VERSION, Plan};
use crate::template::pattern::{PathPattern, RenderCtx, RenderError};
use crate::template::{Fallback, Template, stem_chars};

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
    planner.max_year = max_year(now);
    planner.skipped.extend(scanned.skipped.iter().cloned());
    planner.resolve_assignments(&scanned);

    let jobs: Vec<Job<'_>> = scanned
        .files
        .iter()
        .filter_map(|file| planner.classify(file))
        .collect();
    let found: Vec<Option<(Date, DateSource)>> = jobs
        .par_iter()
        .map(|job| {
            if !job.pattern.is_some_and(PathPattern::has_date) {
                return None;
            }
            match job.name_date {
                Some(d) => Some((d, DateSource::Name)),
                None => dates(job.file, job.category),
            }
        })
        .collect();
    for (job, date) in jobs.iter().zip(found) {
        planner.place(job, date);
    }
    if !planner.assign_issues.is_empty() {
        return Err(OrganizeError::InvalidAssignments(planner.assign_issues));
    }
    Ok(planner.finish(&scanned.dirs))
}

pub(crate) enum DirError {
    Missing,
    NotADir,
    Io(io::Error),
}

pub(crate) fn resolve_dir(fs: &dyn FileSystem, path: &Path) -> Result<PathBuf, DirError> {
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

/// The last year a name date may have: next year, in UTC.
fn max_year(now: SystemTime) -> i16 {
    jiff::Timestamp::try_from(now)
        .map(|t| {
            jiff::tz::TimeZone::UTC
                .to_datetime(t)
                .year()
                .saturating_add(1)
        })
        .unwrap_or(i16::MAX)
}

/// A file that needs a target.
struct Job<'a> {
    file: &'a ScannedFile,
    category: Category,
    /// The rule or fallback path; `None` for an assigned file.
    pattern: Option<&'a PathPattern>,
    /// The assignment placing this file by hand.
    assigned: Option<&'a Assignment>,
    /// From the fallback path.
    fallback: bool,
    /// Values the rule's `match.name` captured.
    captures: Vec<(&'a str, String)>,
    /// The date captured from the name, when the rule captures `year`.
    name_date: Option<Date>,
}

/// Names in one directory, grouped by folder key, plus the ` (n)` family
/// index: base key (one suffix removed) → keys of the suffixed names.
#[derive(Default, Clone)]
struct Listing {
    names: HashMap<String, Vec<OsString>>,
    families: HashMap<String, Vec<String>>,
    /// The directory holds a project marker: nothing may move into it.
    opaque: bool,
}

impl Listing {
    fn insert(&mut self, name: OsString) {
        let key = folder_key_os(&name);
        if !self.names.contains_key(&key)
            && let Some(base) = suffix_base(&key)
        {
            self.families.entry(base).or_default().push(key.clone());
        }
        self.names.entry(key).or_default().push(name);
    }
}

/// Moves already planned into one folder, indexed like [`Listing`].
#[derive(Default)]
struct PlannedDir {
    by_key: HashMap<String, Planned>,
    families: HashMap<String, Vec<String>>,
}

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
    /// Planned targets per folder.
    targets: HashMap<PathBuf, PlannedDir>,
    moves: Vec<Action>,
    hashes: HashMap<PathBuf, blake3::Hash>,
    skipped: Vec<Skip>,
    already_placed: usize,
    folders: BTreeMap<PathBuf, FolderAcc>,
    sources: BTreeMap<PathBuf, usize>,
    date_sources: BTreeMap<DateSource, usize>,
    no_rule_extensions: BTreeMap<String, usize>,
    renamed: Vec<Renamed>,
    /// Upper bound for years captured from names.
    max_year: i16,
    /// Whether any rule needs the file's stem.
    needs_stem: bool,
    rule_counts: Vec<usize>,
    leftovers: Vec<Leftover>,
    /// Assigned files by absolute path.
    assigned: HashMap<PathBuf, &'a Assignment>,
    assign_report: Option<AssignReport>,
    assign_issues: Vec<AssignIssue>,
}

/// What the scan did with an entry.
enum Scanned {
    /// Index into `ScanResult::files`.
    File(usize),
    /// Left alone.
    Skipped(SkipReason),
}

/// Scanned entries by assignment key, and folder listings read on demand.
#[derive(Default)]
struct KeyIndex {
    exact: HashMap<String, Scanned>,
    /// NFC key → the exact keys it stands for.
    nfc: HashMap<String, Vec<String>>,
    listings: HashMap<PathBuf, HashSet<OsString>>,
}

/// What an assignment key names.
enum KeyTarget {
    /// The scanned file at this index.
    File(usize),
    /// An entry the scan left alone: the file stays.
    Skip(SkipReason),
    /// A problem with the key.
    Issue(&'static str, String),
}

/// `path` below `base` as `/`-joined components; `None` when not UTF-8.
fn rel_key(path: &Path, base: &Path) -> Option<String> {
    let rel = path.strip_prefix(base).ok()?;
    let mut out = String::new();
    for c in rel.components() {
        let Component::Normal(name) = c else {
            return None;
        };
        if !out.is_empty() {
            out.push('/');
        }
        out.push_str(name.to_str()?);
    }
    Some(out)
}

const KEY_HINT: &str = "write paths relative to the folder, as --leftovers prints them";

/// Problems a key has on its own, before any filesystem access.
fn key_problem(key: &str) -> Option<String> {
    if key.is_empty() {
        return Some("the key is empty".to_owned());
    }
    if key.starts_with('/') || key.starts_with("./") {
        return Some(format!("`{key}`: {KEY_HINT}"));
    }
    if key.split('/').any(|c| matches!(c, "" | "." | "..")) {
        return Some(format!(
            "`{key}` has an empty, `.` or `..` part; {KEY_HINT}"
        ));
    }
    if cfg!(windows) {
        let b = key.as_bytes();
        let drive = b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':';
        if drive || key.contains('\\') {
            return Some(format!("`{key}`: {KEY_HINT}"));
        }
    }
    None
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
            max_year: i16::MAX,
            needs_stem: req.template.rules.iter().any(|r| r.matcher.uses_name()),
            rule_counts: vec![0; req.template.rules.len()],
            leftovers: Vec::new(),
            assigned: HashMap::new(),
            assign_report: None,
            assign_issues: Vec::new(),
        }
    }

    /// Match every assignment key to a scanned file (spec §8.2); problems
    /// go to `assign_issues`, skipped entries to the assignment report.
    fn resolve_assignments(&mut self, scanned: &ScanResult) {
        let Some(assignments) = &self.req.assignments else {
            return;
        };
        let assignments: &'a super::assign::Assignments = assignments;
        self.assign_issues
            .extend(self.req.assignment_issues.iter().cloned());
        let mut report = AssignReport::default();
        let mut keys = KeyIndex::default();
        let files = scanned
            .files
            .iter()
            .enumerate()
            .map(|(i, f)| (&f.path, Scanned::File(i)));
        let skips = scanned
            .skipped
            .iter()
            .map(|s| (&s.path, Scanned::Skipped(s.reason)));
        for (path, entry) in files.chain(skips) {
            if let Some(key) = rel_key(path, self.source) {
                keys.nfc
                    .entry(key.nfc().collect())
                    .or_default()
                    .push(key.clone());
                keys.exact.insert(key, entry);
            }
        }
        for a in assignments.iter() {
            match self.resolve_key(&a.key, &mut keys) {
                KeyTarget::File(i) => {
                    self.assigned.insert(scanned.files[i].path.clone(), a);
                }
                KeyTarget::Skip(reason) => report.skipped.push(AssignSkip {
                    key: a.key.clone(),
                    reason,
                }),
                KeyTarget::Issue(code, message) => {
                    self.assign_issues
                        .push(AssignIssue::new(code, Some(&a.key), message));
                }
            }
        }
        self.assign_report = Some(report);
    }

    /// Exact names win over normalization variants, whether the scan took
    /// the file, skipped it or never listed it: a key never moves a file
    /// other than the one it spells.
    fn resolve_key(&self, key: &str, keys: &mut KeyIndex) -> KeyTarget {
        if let Some(message) = key_problem(key) {
            return KeyTarget::Issue("not_found", message);
        }
        if !self.req.recursive && key.contains('/') {
            return KeyTarget::Issue(
                "not_found",
                format!("`{key}` is inside a subfolder; add -R to place files from subfolders"),
            );
        }
        if let Some(target) = self.scanned_key(key, keys) {
            return target;
        }
        if let Some(target) = self.walk_key(key, keys) {
            return target;
        }
        let key_nfc: String = key.nfc().collect();
        match keys.nfc.get(&key_nfc).map(Vec::as_slice) {
            Some([one]) => {
                if let Some(target) = self.scanned_key(one, keys) {
                    return target;
                }
            }
            Some(many @ [_, _, ..]) => {
                let names: Vec<String> = many.iter().map(|k| format!("{k:?}")).collect();
                return KeyTarget::Issue(
                    "ambiguous_key",
                    format!(
                        "`{key}` matches several files that differ only in Unicode normalization: {}; write the exact name",
                        names.join(", ")
                    ),
                );
            }
            _ => {}
        }
        KeyTarget::Issue(
            "not_found",
            format!("no file `{key}`; re-run with --leftovers for the exact paths"),
        )
    }

    /// A key the scan listed, or one below a folder it skipped.
    fn scanned_key(&self, key: &str, keys: &KeyIndex) -> Option<KeyTarget> {
        match keys.exact.get(key) {
            Some(Scanned::File(i)) => return Some(KeyTarget::File(*i)),
            Some(Scanned::Skipped(reason)) => {
                return Some(match self.fs.entry(&self.source.join(key)) {
                    Ok((EntryKind::Dir, _)) => {
                        KeyTarget::Issue("not_a_file", format!("`{key}` is a folder, not a file"))
                    }
                    _ => KeyTarget::Skip(*reason),
                });
            }
            None => {}
        }
        key.match_indices('/')
            .find_map(|(at, _)| match keys.exact.get(&key[..at]) {
                Some(Scanned::Skipped(reason)) => Some(KeyTarget::Skip(*reason)),
                _ => None,
            })
    }

    /// Find a key the scan never listed, one exact name at a time, so a
    /// wrong-case key is not found even on case-insensitive disks.
    fn walk_key(&self, key: &str, keys: &mut KeyIndex) -> Option<KeyTarget> {
        let mut path = self.source.to_path_buf();
        for part in key.split('/') {
            let names = match keys.listings.entry(path.clone()) {
                Entry::Occupied(e) => e.into_mut(),
                Entry::Vacant(e) => e.insert(
                    list_names(&path)
                        .map(HashSet::from_iter)
                        .unwrap_or_default(),
                ),
            };
            if !names.contains(OsStr::new(part)) {
                return None;
            }
            path.push(part);
        }
        match self.fs.entry(&path) {
            Ok((EntryKind::File, _)) => Some(KeyTarget::Skip(SkipReason::Excluded)),
            Ok((EntryKind::Dir, _)) => Some(KeyTarget::Issue(
                "not_a_file",
                format!("`{key}` is a folder, not a file"),
            )),
            Ok(_) => Some(KeyTarget::Skip(SkipReason::NotARegularFile)),
            Err(_) => None,
        }
    }

    /// Whether some rule matches the file (for the `overrides` count).
    fn any_rule_matches(
        &self,
        name: &OsStr,
        stem: Option<&[char]>,
        category: Category,
        size: u64,
    ) -> bool {
        self.template.rules.iter().any(|r| {
            r.matcher
                .match_captures(name, stem, category, size, self.max_year)
                .is_some()
        })
    }

    /// An assigned file stays where it is.
    fn assign_skip(&mut self, file: &ScannedFile, key: &str, reason: SkipReason) {
        self.skip(&file.path, reason);
        if let Some(report) = &mut self.assign_report {
            report.skipped.push(AssignSkip {
                key: key.to_owned(),
                reason,
            });
        }
    }

    /// Place an assigned file in its folder (spec §8.4).
    fn place_assigned(&mut self, job: &Job<'_>, a: &Assignment) {
        let file = job.file;
        let Some(name) = file.path.file_name() else {
            return;
        };
        let folder = match self.resolve_folder(&a.segments) {
            Ok(folder) => folder,
            Err(SkipReason::UnsafeTarget | SkipReason::TargetDirBlocked) => {
                self.assign_issues.push(AssignIssue::new(
                    "invalid_target",
                    Some(&a.key),
                    format!(
                        "`{}` is inside a project, bundle or protected folder, or a file is in the way",
                        a.segments.join("/")
                    ),
                ));
                return;
            }
            Err(reason) => return self.assign_skip(file, &a.key, reason),
        };
        if file.path.parent() == Some(folder.path.as_path()) {
            self.already_placed += 1;
            if let Some(report) = &mut self.assign_report {
                report.already_placed += 1;
            }
            self.moves.push(Action::Pin {
                path: file.path.clone(),
                stamp: file.stamp,
            });
            return;
        }
        let (target, renamed) = match self.choose_target(file, name, &folder) {
            Ok(choice) => choice,
            Err(reason) => return self.assign_skip(file, &a.key, reason),
        };
        if path_too_long(&target) {
            return self.assign_skip(file, &a.key, SkipReason::PathTooLong);
        }
        if let Some(report) = &mut self.assign_report {
            report.planned += 1;
        }
        self.commit(job, folder, target, renamed, false, None);
    }

    /// Skip a file the plan leaves without a place; it is also a leftover.
    fn leave(&mut self, file: &ScannedFile, category: Category, reason: SkipReason) {
        self.skip(&file.path, reason);
        self.leftovers.push(Leftover {
            path: file.path.clone(),
            reason,
            category,
            size: file.stamp.size,
        });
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
            captures: &[],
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
        let stem = if self.needs_stem {
            stem_chars(name)
        } else {
            None
        };
        if let Some(&assigned) = self.assigned.get(&file.path) {
            if self.any_rule_matches(name, stem.as_deref(), category, size)
                && let Some(report) = &mut self.assign_report
            {
                report.overrides += 1;
            }
            return Some(Job {
                file,
                category,
                pattern: None,
                assigned: Some(assigned),
                fallback: false,
                captures: Vec::new(),
                name_date: None,
            });
        }
        if !self.req.include_hand_placed && self.req.pins.is_hand_placed(&file.path, file.stamp) {
            self.skip(&file.path, SkipReason::HandPlaced);
            return None;
        }
        let max_year = self.max_year;
        let find_rule = |stem: Option<&[char]>| {
            template.rules.iter().enumerate().find_map(|(i, rule)| {
                rule.matcher
                    .match_captures(name, stem, category, size, max_year)
                    .map(|caps| (i, rule, caps))
            })
        };
        let found = find_rule(stem.as_deref());
        // The ` (n)` dirust adds on a name clash is not part of the name: a
        // file already where its name without it belongs stays there, unless
        // an earlier rule wants the full name.
        if let Some(base) = stem.as_deref().and_then(without_suffix)
            && let Some((i, rule, caps)) = find_rule(Some(base))
            && found.as_ref().is_none_or(|(j, _, _)| *j >= i)
            && rule.matcher.uses_name()
        {
            let date = caps.date.filter(|_| rule.captures_date());
            // Bytes, not NFC characters: ` (n)` is ASCII, `{stem}` is raw.
            let raw = stem_of(file).and_then(|s| s.rfind(" (").map(|at| &s[..at]));
            if self.in_place(file, raw, category, &rule.path, &caps.values, date) {
                self.rule_counts[i] += 1;
                self.already_placed += 1;
                return None;
            }
        }
        let (pattern, fallback, captures, name_date) = match found {
            Some((i, rule, caps)) => {
                self.rule_counts[i] += 1;
                let name_date = if rule.captures_date() {
                    caps.date
                } else {
                    None
                };
                (&rule.path, false, caps.values, name_date)
            }
            None => match &template.fallback {
                Fallback::Path(pattern) => (pattern, true, Vec::new(), None),
                Fallback::Skip => {
                    let ext = extension_lower(name).unwrap_or_default();
                    *self.no_rule_extensions.entry(ext).or_default() += 1;
                    self.leave(file, category, SkipReason::NoRule);
                    return None;
                }
            },
        };
        if pattern.uses_name() && name.to_str().is_none() {
            self.skip(&file.path, SkipReason::InvalidName);
            return None;
        }
        if self.in_place(file, stem_of(file), category, pattern, &captures, name_date) {
            self.already_placed += 1;
            return None;
        }
        Some(Job {
            file,
            category,
            pattern: Some(pattern),
            assigned: None,
            fallback,
            captures,
            name_date,
        })
    }

    /// Whether the file already sits in a folder `pattern` would pick for
    /// `stem`.
    fn in_place(
        &self,
        file: &ScannedFile,
        stem: Option<&str>,
        category: Category,
        pattern: &PathPattern,
        captures: &[(&str, String)],
        name_date: Option<Date>,
    ) -> bool {
        let (Some(parent), Some(name)) = (file.path.parent(), file.path.file_name()) else {
            return false;
        };
        if !is_within(parent, self.dest) {
            return false;
        }
        let ext = extension_lower(name);
        let mut ctx = self.ctx(file, category, ext.as_deref());
        ctx.stem = stem;
        ctx.captures = captures;
        ctx.date = name_date;
        pattern.matches_shape(&relative_segments(parent, self.dest), &ctx)
    }

    fn place(&mut self, job: &Job<'_>, date: Option<(Date, DateSource)>) {
        let file = job.file;
        let pattern = match (job.pattern, job.assigned) {
            (Some(pattern), _) => pattern,
            (None, Some(a)) => return self.place_assigned(job, a),
            (None, None) => return,
        };
        let date_source = if pattern.has_date() {
            match date {
                Some((_, source)) => Some(source),
                None => return self.leave(file, job.category, SkipReason::NoDate),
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
        ctx.captures = &job.captures;
        let rendered = match pattern.render_checked(&ctx) {
            Ok(rendered) => rendered,
            Err(RenderError::MissingName) => return self.skip(&file.path, SkipReason::InvalidName),
            Err(RenderError::MissingDate) => {
                return self.leave(file, job.category, SkipReason::NoDate);
            }
            // Unreachable when vars come from `resolve_vars`.
            Err(RenderError::MissingVariable(_)) => {
                return self.leave(file, job.category, SkipReason::NoRule);
            }
        };
        let from_name_unsafe = rendered
            .captured
            .iter()
            .zip(&rendered.segments)
            .any(|(captured, segment)| *captured && unsafe_name(segment));
        if from_name_unsafe {
            return self.skip(&file.path, SkipReason::UnsafeTarget);
        }
        let (segments, changed) = (rendered.segments, rendered.changed);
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
                let names = entries
                    .map(|e| e.map(|e| e.file_name()))
                    .collect::<io::Result<Vec<OsString>>>()
                    .ok()?;
                let mut listing = Listing {
                    opaque: project_marker(&names).is_some(),
                    ..Listing::default()
                };
                for name in names {
                    listing.insert(name);
                }
                Some(listing)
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
                if let Some(names) = listing.names.get(&key) {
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
                            // An existing level below dest: never into a
                            // bundle, a project or a protected folder.
                            if is_bundle(&chosen)
                                || self.req.protected.is_protected(&candidate)
                                || self.listing(&candidate).is_some_and(|l| l.opaque)
                            {
                                return Err(SkipReason::UnsafeTarget);
                            }
                            path = candidate;
                            continue;
                        }
                        Ok(_) => return Err(SkipReason::TargetDirBlocked),
                        Err(_) => return Err(SkipReason::Unreadable),
                    }
                }
            }
            // A file already planned under this name blocks the folder.
            if self
                .targets
                .get(&path)
                .is_some_and(|t| t.by_key.contains_key(&key))
            {
                return Err(SkipReason::TargetDirBlocked);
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

    /// Whether `key` is used in `folder`: on disk, by a planned move or by a
    /// planned new folder.
    fn is_taken(&self, folder: &Folder, key: &str) -> bool {
        let on_disk = !folder.new
            && self
                .listings
                .get(&folder.path)
                .and_then(Option::as_ref)
                .is_some_and(|l| l.names.contains_key(key));
        on_disk
            || self
                .targets
                .get(&folder.path)
                .is_some_and(|t| t.by_key.contains_key(key))
            || self
                .new_dirs
                .get(&folder.path)
                .is_some_and(|d| d.contains_key(key))
    }

    /// The target path, and whether it got a ` (n)` suffix.
    fn choose_target(
        &mut self,
        file: &ScannedFile,
        name: &OsStr,
        folder: &Folder,
    ) -> Result<(PathBuf, bool), SkipReason> {
        if !folder.new && self.listing(&folder.path).is_none() {
            return Err(SkipReason::Unreadable);
        }
        let key = folder_key_os(name);
        if !self.is_taken(folder, &key) {
            return Ok((folder.path.join(name), false));
        }

        // Same content as the name or one of its ` (n)` siblings stays put.
        let mut on_disk: Vec<OsString> = Vec::new();
        if !folder.new
            && let Some(listing) = self.listings.get(&folder.path).and_then(Option::as_ref)
        {
            let family = listing.families.get(&key).into_iter().flatten();
            for k in std::iter::once(&key).chain(family) {
                on_disk.extend(listing.names.get(k).into_iter().flatten().cloned());
            }
        }
        on_disk.sort_by(|a, b| a.as_encoded_bytes().cmp(b.as_encoded_bytes()));
        for candidate in on_disk {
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
        let planned: Vec<(PathBuf, u64)> = self
            .targets
            .get(&folder.path)
            .map(|t| {
                let family = t.families.get(&key).into_iter().flatten();
                std::iter::once(&key)
                    .chain(family)
                    .filter_map(|k| t.by_key.get(k))
                    .map(|p| (p.source.clone(), p.size))
                    .collect()
            })
            .unwrap_or_default();
        for (other, size) in planned {
            if size == file.stamp.size && self.same_content(&file.path, &other)? {
                return Err(SkipReason::DuplicateInSource);
            }
        }

        let (stem, ext) = split_name(name);
        let stem = stem.to_str().ok_or(SkipReason::InvalidName)?;
        let ext = match &ext {
            Some(ext) => ext.to_str().ok_or(SkipReason::InvalidName)?,
            None => "",
        };
        for n in 1u64.. {
            let candidate = format!("{stem} ({n}){ext}");
            if candidate.len() > MAX_NAME_BYTES {
                return Err(SkipReason::PathTooLong);
            }
            if !self.is_taken(folder, &folder_key(&candidate)) {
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
        let target_key = target.file_name().map(folder_key_os).unwrap_or_default();
        let planned_dir = self.targets.entry(folder.path.clone()).or_default();
        if let Some(base) = suffix_base(&target_key) {
            planned_dir
                .families
                .entry(base)
                .or_default()
                .push(target_key.clone());
        }
        planned_dir.by_key.insert(
            target_key,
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
        acc.special |= job.fallback || changed || job.assigned.is_some();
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
            pinned: job.assigned.is_some(),
        });
    }

    /// Walked folders the plan empties (spec §7.5, `-R` only), deepest first.
    ///
    /// A folder is removable when every entry it holds is a file moving out
    /// or a removable subfolder, and nothing the plan creates or moves into
    /// lies inside it. Never the root, `dest`, or an ancestor of `dest`.
    fn removable_dirs(&self, dirs: &[ScannedDir]) -> Vec<PathBuf> {
        let mut moved_out: HashMap<&Path, usize> = HashMap::new();
        // Every anchor (created folder, move target folder) and all its
        // ancestors: none of them may be removed. Shared ancestors are
        // inserted once, so this is linear in the number of distinct paths.
        let mut anchored: HashSet<&Path> = HashSet::new();
        for path in &self.create_order {
            anchor_with_ancestors(path, &mut anchored);
        }
        for action in &self.moves {
            if let Action::Move { from, to, .. } = action {
                if let Some(parent) = from.parent() {
                    *moved_out.entry(parent).or_default() += 1;
                }
                if let Some(parent) = to.parent() {
                    anchor_with_ancestors(parent, &mut anchored);
                }
            }
        }
        let mut order: Vec<&ScannedDir> = dirs.iter().collect();
        order.sort_by(|a, b| {
            let depth = |d: &ScannedDir| d.path.components().count();
            depth(b)
                .cmp(&depth(a))
                .then_with(|| a.path.as_os_str().cmp(b.path.as_os_str()))
        });
        let mut removed_children: HashMap<&Path, usize> = HashMap::new();
        let mut removable: Vec<PathBuf> = Vec::new();
        for dir in order {
            let path = dir.path.as_path();
            if path == self.source || is_within(self.dest, path) || anchored.contains(path) {
                continue;
            }
            let children = removed_children.get(path).copied().unwrap_or(0);
            let moved = moved_out.get(path).copied().unwrap_or(0);
            // Only folders our moves empty: one that was already empty (0 == 0)
            // is the user's structure and stays.
            if dir.entries > 0 && dir.entries == moved + children {
                if let Some(parent) = path.parent() {
                    *removed_children.entry(parent).or_default() += 1;
                }
                removable.push(path.to_path_buf());
            }
        }
        removable
    }

    fn finish(mut self, dirs: &[ScannedDir]) -> (Plan, PlanReport) {
        let removed_dirs = if self.req.recursive {
            self.removable_dirs(dirs)
        } else {
            Vec::new()
        };
        let mut actions: Vec<Action> = self
            .create_order
            .drain(..)
            .map(|path| Action::CreateDir { path })
            .collect();
        actions.append(&mut self.moves);
        actions.extend(
            removed_dirs
                .iter()
                .map(|path| Action::RemoveEmptyDir { path: path.clone() }),
        );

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
            removed_dirs,
            rule_counts: self.rule_counts,
            assigned: self.assign_report.map(|mut a| {
                a.skipped.sort_by(|x, y| x.key.cmp(&y.key));
                a.total = a.planned + a.already_placed + a.skipped.len();
                a
            }),
            leftovers: {
                let mut leftovers = self.leftovers;
                leftovers.sort_by(|a, b| a.path.as_os_str().cmp(b.path.as_os_str()));
                leftovers
            },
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

/// Insert `path` and its ancestors, stopping at the first one already in
/// the set (its ancestors are there too).
fn anchor_with_ancestors<'p>(path: &'p Path, anchored: &mut HashSet<&'p Path>) {
    for ancestor in path.ancestors() {
        if !anchored.insert(ancestor) {
            break;
        }
    }
}

/// The stem without a ` (n)` clash suffix. At most 3 digits, so a year as in
/// `Trip (2019)` stays part of the name.
fn without_suffix(stem: &[char]) -> Option<&[char]> {
    let inner = stem.strip_suffix(&[')'])?;
    let digits = inner
        .iter()
        .rev()
        .take_while(|c| c.is_ascii_digit())
        .count();
    if !(1..=3).contains(&digits) {
        return None;
    }
    inner[..inner.len() - digits]
        .strip_suffix(&[' ', '('])
        .filter(|base| !base.is_empty())
}

/// The key with one ` (n)` suffix removed (`a (2).jpg` → `a.jpg`), or
/// `None` when it has no such suffix.
fn suffix_base(key: &str) -> Option<String> {
    let (stem, ext) = split_name(OsStr::new(key));
    let stem = stem.to_str()?;
    let inner = stem.strip_suffix(')')?;
    let open = inner.rfind(" (")?;
    let digits = &inner[open + 2..];
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let mut base = inner[..open].to_owned();
    if let Some(ext) = ext {
        base.push_str(&ext.to_string_lossy());
    }
    Some(base)
}

#[cfg(windows)]
fn path_too_long(path: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str().encode_wide().count() > 32_000
}

/// Longest usable path in bytes: `PATH_MAX` counts the trailing NUL
/// (Linux 4096, macOS 1024).
#[cfg(all(not(windows), target_os = "macos"))]
const MAX_PATH_BYTES: usize = 1023;
#[cfg(all(not(windows), not(target_os = "macos")))]
const MAX_PATH_BYTES: usize = 4095;

/// Room kept in the target folder for a cross-disk temp name
/// (`.dirust-tmp-<op>-<seq>`), so a planned move never fails at apply.
#[cfg(not(windows))]
const TEMP_NAME_ROOM: usize = 64;

#[cfg(not(windows))]
fn path_too_long(path: &Path) -> bool {
    let parent = path.parent().map_or(0, |p| p.as_os_str().len());
    path.as_os_str().len() > MAX_PATH_BYTES || parent + 1 + TEMP_NAME_ROOM > MAX_PATH_BYTES
}
