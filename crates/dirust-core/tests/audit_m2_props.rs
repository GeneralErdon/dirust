#![allow(clippy::unwrap_used, clippy::expect_used)]
#![cfg(unix)]
//! Auditor (M2 Task 12): property tests for `organize`.
//!
//! Random small trees with hostile names (NFC/NFD twins, case twins, spaces,
//! dots, leading dashes, emoji, RTL override, invalid UTF-8, names close to
//! 255 bytes), random built-in templates, folder languages, `-R` and
//! destination layouts (dest = source, dest inside source, sibling dest).
//!
//! - `organize_is_idempotent`: plan → apply → plan gives zero actions.
//! - `organize_never_loses_a_file`: the multiset of content hashes under the
//!   test tree is unchanged after apply.
//! - `targets_stay_in_dest_and_names_are_kept`: every `Move.to` is inside
//!   dest (as text and as a real path after apply), has no `.`/`..`
//!   component, and its file name is the source name or its ` (n)` form.
//! - `apply_then_undo_is_identity`: apply + undo restores the exact tree.

mod common;

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime};

use common::{snapshot, touch_old};
use dirust_core::classify::Category;
use dirust_core::execute::{ApplyContext, ApplyReport, apply};
use dirust_core::fsops::{FileSystem, RealFs};
use dirust_core::journal::OperationStatus;
use dirust_core::names::FolderLanguage;
use dirust_core::organize::date::DateSource;
use dirust_core::organize::report::PlanReport;
use dirust_core::organize::scan::ScannedFile;
use dirust_core::organize::{OrganizeRequest, organize_plan_with};
use dirust_core::paths::{AppDirs, ProtectedPaths};
use dirust_core::plan::{Action, Plan};
use dirust_core::progress::{CancelToken, NoProgress};
use dirust_core::session::Session;
use dirust_core::template::resolve_vars;
use dirust_core::template::store::TemplateStore;
use dirust_core::undo::build_undo_plan;
use jiff::civil::{Date, date};
use proptest::prelude::*;

const TEMPLATES: [&str; 6] = [
    "by-type",
    "by-date",
    "photos",
    "photos-trip",
    "documents",
    "downloads",
];

/// Folders (relative to the source) files may start in.
const DIRS: [&str; 8] = [
    "",
    "sub",
    "Images",
    "images",
    "2024",
    "sub/deep",
    "Documents",
    "Ima\u{301}genes",
];

/// Values for `photos-trip`'s `event` variable, hostile ones included.
fn events() -> Vec<String> {
    vec![
        "Rome".to_owned(),
        "../../etc".to_owned(),
        "/abs".to_owned(),
        "C:\\x".to_owned(),
        "\\\\srv\\s".to_owned(),
        "CON".to_owned(),
        "a/b".to_owned(),
        String::new(),
        " . ".to_owned(),
        "..".to_owned(),
        "\u{202E}gpj.exe".to_owned(),
        "x".repeat(300),
    ]
}

#[derive(Debug, Clone)]
struct FileSpec {
    dir: usize,
    name: Vec<u8>,
    content: u8,
}

#[derive(Debug, Clone)]
struct Case {
    files: Vec<FileSpec>,
    template: usize,
    spanish: bool,
    recursive: bool,
    dest_mode: u8,
    event: usize,
}

fn stem() -> impl Strategy<Value = Vec<u8>> {
    let hostile: Vec<Vec<u8>> = vec![
        "caf\u{e9}".as_bytes().to_vec(),
        "cafe\u{301}".as_bytes().to_vec(),
        b"a b".to_vec(),
        b" lead".to_vec(),
        b"trail. ".to_vec(),
        b"-rf".to_vec(),
        b"--help".to_vec(),
        b"..x".to_vec(),
        b"x..".to_vec(),
        "emoji\u{1F600}".as_bytes().to_vec(),
        "\u{202E}gpj".as_bytes().to_vec(),
        b"report (1)".to_vec(),
        b"CON".to_vec(),
        b"a.b.c".to_vec(),
        b"bad\xff\xfe".to_vec(),
    ];
    prop_oneof![
        // Frequent short names so collisions and case twins are common.
        12 => prop::sample::select(vec!["photo", "Photo", "PHOTO", "a", "A"])
            .prop_map(|s| s.as_bytes().to_vec()),
        8 => prop::sample::select(hostile),
        2 => "[a-zA-Z0-9 _-]{1,10}".prop_map(String::into_bytes),
        2 => (238usize..=250).prop_map(|n| vec![b'L'; n]),
    ]
}

fn ext() -> impl Strategy<Value = &'static str> {
    prop::sample::select(vec![
        "", ".jpg", ".JPG", ".jpeg", ".png", ".pdf", ".Pdf", ".mp4", ".mov", ".txt", ".zip",
        ".tar.gz", ".exe", ".weird", ".mp3", ".",
    ])
}

fn file_spec() -> impl Strategy<Value = FileSpec> {
    (0..DIRS.len(), stem(), ext(), 0u8..5).prop_map(|(dir, mut name, ext, content)| {
        name.extend_from_slice(ext.as_bytes());
        name.truncate(255);
        FileSpec { dir, name, content }
    })
}

fn case() -> impl Strategy<Value = Case> {
    (
        prop::collection::vec(file_spec(), 1..12),
        0..TEMPLATES.len(),
        any::<bool>(),
        any::<bool>(),
        0u8..3,
        0..12usize,
    )
        .prop_map(
            |(files, template, spanish, recursive, dest_mode, event)| Case {
                files,
                template,
                spanish,
                recursive,
                dest_mode,
                event,
            },
        )
}

fn content_of(i: u8) -> Vec<u8> {
    if i == 0 {
        Vec::new()
    } else {
        format!("content number {i}").into_bytes()
    }
}

/// A fake effective date derived from the file size: stable across moves
/// (names may change by a suffix, content never does).
fn fake_date(file: &ScannedFile, _category: Category) -> Option<(Date, DateSource)> {
    let s = file.stamp.size;
    let year = 2000 + i16::try_from(s % 25).unwrap();
    let month = 1 + i8::try_from(s % 12).unwrap();
    let day = 1 + i8::try_from(s % 28).unwrap();
    Some((date(year, month, day), DateSource::Modified))
}

struct Fx {
    _tmp: tempfile::TempDir,
    base: PathBuf,
    src: PathBuf,
    dest: PathBuf,
    protected: ProtectedPaths,
    session: Session,
}

impl Fx {
    fn build(case: &Case) -> Fx {
        let tmp = tempfile::tempdir().unwrap();
        let base = RealFs.canonicalize(tmp.path()).unwrap();
        let src = base.join("src");
        fs::create_dir(&src).unwrap();
        let dest = match case.dest_mode {
            0 => src.clone(),
            1 => src.join("sorted"),
            _ => base.join("dest"),
        };
        fs::create_dir_all(&dest).unwrap();
        for f in &case.files {
            let name = OsStr::from_bytes(&f.name);
            // APFS refuses names that are not UTF-8 (EILSEQ).
            let unsupported = cfg!(target_os = "macos") && std::str::from_utf8(&f.name).is_err();
            if unsupported
                || f.name.is_empty()
                || f.name == b"."
                || f.name == b".."
                || f.name.contains(&b'/')
            {
                continue;
            }
            let dir = src.join(DIRS[f.dir]);
            fs::create_dir_all(&dir).unwrap();
            let path = dir.join(name);
            if path.symlink_metadata().is_ok() {
                continue;
            }
            fs::write(&path, content_of(f.content)).unwrap();
            touch_old(&path);
        }
        let protected = ProtectedPaths::new(
            &base.join("home"),
            &AppDirs {
                config_dir: base.join("cfg"),
                data_dir: base.join("data"),
            },
        );
        fs::create_dir(base.join("data")).unwrap();
        let session = Session::open_at(
            &base.join("data/apply.lock"),
            &base.join("data/journal.db"),
            &RealFs,
        )
        .unwrap();
        Fx {
            _tmp: tmp,
            base,
            src,
            dest,
            protected,
            session,
        }
    }

    fn req(&self, case: &Case) -> OrganizeRequest {
        let store = TemplateStore::new(self.base.join("no-user-templates"));
        let template = store.load(TEMPLATES[case.template]).unwrap();
        let mut set = BTreeMap::new();
        if TEMPLATES[case.template] == "photos-trip" {
            set.insert("event".to_owned(), events()[case.event].clone());
        }
        let vars = resolve_vars(&template, &set).unwrap();
        OrganizeRequest {
            source: self.src.clone(),
            dest: self.dest.clone(),
            template,
            template_label: TEMPLATES[case.template].to_owned(),
            vars,
            recursive: case.recursive,
            include_hidden: false,
            exclude: vec![],
            min_age: Duration::from_secs(60),
            lang: if case.spanish {
                FolderLanguage::Es
            } else {
                FolderLanguage::En
            },
            protected: self.protected.clone(),
            assignments: None,
            assignment_issues: Vec::new(),
            pins: Default::default(),
            include_hand_placed: false,
        }
    }

    fn plan(&self, case: &Case) -> (Plan, PlanReport) {
        organize_plan_with(&self.req(case), &RealFs, SystemTime::now(), &fake_date).unwrap()
    }

    fn apply(&mut self, plan: &Plan) -> ApplyReport {
        apply(
            plan,
            ApplyContext {
                fs: &RealFs,
                session: &mut self.session,
                protected: &self.protected,
                progress: &NoProgress,
                cancel: &CancelToken::default(),
            },
        )
        .unwrap_or_else(|e| panic!("apply rejected an organize plan: {e}\n{plan:#?}"))
    }

    /// Roots whose content the properties look at (never the data dir).
    fn roots(&self) -> Vec<PathBuf> {
        if self.dest.starts_with(&self.src) {
            vec![self.src.clone()]
        } else {
            vec![self.src.clone(), self.dest.clone()]
        }
    }

    fn hashes(&self) -> Vec<String> {
        fn walk(dir: &Path, out: &mut Vec<String>) {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                let meta = path.symlink_metadata().unwrap();
                if meta.is_dir() {
                    walk(&path, out);
                } else if meta.is_file() {
                    out.push(blake3::hash(&fs::read(&path).unwrap()).to_hex().to_string());
                }
            }
        }
        let mut out = Vec::new();
        for root in self.roots() {
            walk(&root, &mut out);
        }
        out.sort();
        out
    }

    fn snapshot(&self) -> Vec<Snapshot> {
        self.roots().iter().map(|r| snapshot(r)).collect()
    }
}

/// What `common::snapshot` returns for one root.
type Snapshot = Vec<(PathBuf, Option<Vec<u8>>, i64)>;

/// Whether `target` is `source` or its ` (n)` form (`stem (n).ext`; names
/// without an extension get ` (n)` at the end).
fn is_kept_name(source: &OsStr, target: &OsStr) -> bool {
    if source == target {
        return true;
    }
    let (Some(source), Some(target)) = (source.to_str(), target.to_str()) else {
        return false;
    };
    let path = Path::new(source);
    let (stem, ext) = match (path.file_stem(), path.extension()) {
        (Some(stem), Some(ext)) if !ext.is_empty() => (
            stem.to_str().unwrap().to_owned(),
            format!(".{}", ext.to_str().unwrap()),
        ),
        _ => (source.to_owned(), String::new()),
    };
    let Some(rest) = target.strip_prefix(&format!("{stem} (")) else {
        return false;
    };
    let Some(digits) = rest.strip_suffix(&format!("){ext}")) else {
        return false;
    };
    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) && !digits.starts_with('0')
}

fn only_normal_components(path: &Path) -> bool {
    path.components()
        .all(|c| matches!(c, Component::RootDir | Component::Normal(_)))
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn organize_is_idempotent(case in case()) {
        let mut fx = Fx::build(&case);
        let (plan, _) = fx.plan(&case);
        let report = fx.apply(&plan);
        prop_assert_eq!(report.status, OperationStatus::Completed, "{:#?}", report);
        let (again, again_report) = fx.plan(&case);
        prop_assert!(
            again.actions.is_empty(),
            "second plan is not empty:\n{:#?}\nskipped: {:#?}\nfirst plan: {:#?}",
            again.actions,
            again_report.skipped,
            plan.actions
        );
    }

    /// Goal 4: also after the effective dates change (file edited, other
    /// time zone): a file the first run placed, or found already placed,
    /// never moves again. Only files the first run skipped (duplicates,
    /// blocked targets…) may be planned, since their target changed.
    #[test]
    fn organize_is_idempotent_when_dates_change(case in case(), shift in 1u64..400) {
        let mut fx = Fx::build(&case);
        let (plan, first) = fx.plan(&case);
        fx.apply(&plan);
        let other = move |file: &ScannedFile, _c: Category| {
            let s = file.stamp.size + shift;
            let year = 1990 + i16::try_from(s % 35).unwrap();
            let month = 1 + i8::try_from(s % 12).unwrap();
            Some((date(year, month, 1 + i8::try_from(s % 28).unwrap()), DateSource::Created))
        };
        let (again, report) =
            organize_plan_with(&fx.req(&case), &RealFs, SystemTime::now(), &other).unwrap();
        for action in &again.actions {
            if let Action::Move { from, .. } = action {
                prop_assert!(
                    first.skipped.iter().any(|s| &s.path == from),
                    "dates changed and a placed file moved again: {}\n{:#?}\nskipped: {:#?}",
                    from.display(),
                    again.actions,
                    report.skipped
                );
            }
        }
    }

    #[test]
    fn organize_never_loses_a_file(case in case()) {
        let mut fx = Fx::build(&case);
        let before = fx.hashes();
        let (plan, _) = fx.plan(&case);
        fx.apply(&plan);
        let after = fx.hashes();
        prop_assert_eq!(before, after);
    }

    #[test]
    fn targets_stay_in_dest_and_names_are_kept(case in case()) {
        let mut fx = Fx::build(&case);
        let (plan, _) = fx.plan(&case);
        for action in &plan.actions {
            match action {
                Action::Move { from, to, .. } => {
                    prop_assert!(to.starts_with(&fx.dest), "{} escapes {}", to.display(), fx.dest.display());
                    prop_assert!(only_normal_components(to), "{}", to.display());
                    prop_assert!(from.starts_with(&fx.src), "{}", from.display());
                    let (f, t) = (from.file_name().unwrap(), to.file_name().unwrap());
                    prop_assert!(is_kept_name(f, t), "name changed: {:?} -> {:?}", f, t);
                    for c in to.strip_prefix(&fx.dest).unwrap().components() {
                        let Component::Normal(seg) = c else { unreachable!() };
                        prop_assert!(seg.len() <= 255, "segment too long: {:?}", seg);
                    }
                }
                Action::CreateDir { path } => {
                    prop_assert!(path.starts_with(&fx.dest) && path != &fx.dest, "{}", path.display());
                    prop_assert!(only_normal_components(path), "{}", path.display());
                    let name = path.file_name().unwrap();
                    prop_assert!(name != "." && name != ".." && !name.is_empty());
                }
                Action::RemoveEmptyDir { path } => {
                    prop_assert!(path.starts_with(&fx.src) && path != &fx.src, "{}", path.display());
                    prop_assert!(!fx.dest.starts_with(path), "removes an ancestor of dest: {}", path.display());
                }
                other => prop_assert!(false, "unexpected action {:?}", other),
            }
        }
        fx.apply(&plan);
        let real_dest = fs::canonicalize(&fx.dest).unwrap();
        for action in &plan.actions {
            if let Action::Move { to, .. } = action
                && to.symlink_metadata().is_ok()
            {
                let real = fs::canonicalize(to).unwrap();
                prop_assert!(real.starts_with(&real_dest), "{} resolves outside dest", to.display());
            }
        }
    }

    #[test]
    fn apply_then_undo_is_identity(case in case()) {
        let mut fx = Fx::build(&case);
        let before = fx.snapshot();
        let (plan, _) = fx.plan(&case);
        if plan.actions.is_empty() {
            return Ok(());
        }
        let report = fx.apply(&plan);
        prop_assert_eq!(report.status, OperationStatus::Completed);
        let undo = build_undo_plan(fx.session.journal(), None).unwrap();
        let report = fx.apply(&undo);
        prop_assert_eq!(report.status, OperationStatus::Completed, "{:#?}", report);
        prop_assert_eq!(before, fx.snapshot());
    }
}

/// Guard against a vacuous generator: most random cases must plan moves,
/// and some must hit collisions (renames) or duplicate skips.
#[test]
fn generator_exercises_moves_and_collisions() {
    use proptest::strategy::ValueTree;
    use proptest::test_runner::TestRunner;
    let mut runner = TestRunner::deterministic();
    let (mut with_moves, mut with_renames, mut with_skips) = (0, 0, 0);
    for _ in 0..200 {
        let case = case().new_tree(&mut runner).unwrap().current();
        let fx = Fx::build(&case);
        let (plan, report) = fx.plan(&case);
        if plan
            .actions
            .iter()
            .any(|a| matches!(a, Action::Move { .. }))
        {
            with_moves += 1;
        }
        with_renames += usize::from(!report.renamed.is_empty());
        with_skips += usize::from(!report.skipped.is_empty());
    }
    assert!(with_moves > 100, "only {with_moves}/200 cases plan a move");
    assert!(with_renames > 5, "only {with_renames}/200 cases rename");
    assert!(with_skips > 20, "only {with_skips}/200 cases skip");
}
