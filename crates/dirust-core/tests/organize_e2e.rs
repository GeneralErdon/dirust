#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use common::{old_file, snapshot};
use dirust_core::classify::Category;
use dirust_core::execute::{ApplyContext, ApplyReport, apply};
use dirust_core::fsops::{FileSystem, RealFs};
use dirust_core::journal::OperationStatus;
use dirust_core::names::FolderLanguage;
use dirust_core::organize::date::DateSource;
use dirust_core::organize::report::{PlanReport, SkipReason};
use dirust_core::organize::scan::ScannedFile;
use dirust_core::organize::{OrganizeRequest, organize_plan_with};
use dirust_core::paths::{AppDirs, ProtectedPaths};
use dirust_core::plan::{Action, Plan};
use dirust_core::progress::{CancelToken, NoProgress};
use dirust_core::session::Session;
use dirust_core::template::store::TemplateStore;
use dirust_core::undo::build_undo_plan;
use jiff::civil::{Date, date};

struct W {
    _dir: tempfile::TempDir,
    base: PathBuf,
    src: PathBuf,
    protected: ProtectedPaths,
    session: Session,
}

fn world() -> W {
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
    fs::create_dir(base.join("data")).unwrap();
    let session = Session::open_at(
        &base.join("data/apply.lock"),
        &base.join("data/journal.db"),
        &RealFs,
    )
    .unwrap();
    W {
        _dir: dir,
        base,
        src,
        protected,
        session,
    }
}

impl W {
    fn req(&self, template: &str, recursive: bool) -> OrganizeRequest {
        let store = TemplateStore::new(self.base.join("no-user-templates"));
        OrganizeRequest {
            source: self.src.clone(),
            dest: self.src.clone(),
            template: store.load(template).unwrap(),
            template_label: template.to_owned(),
            vars: BTreeMap::new(),
            recursive,
            include_hidden: false,
            exclude: vec![],
            min_age: Duration::from_secs(60),
            lang: FolderLanguage::En,
            protected: self.protected.clone(),
            assignments: None,
            assignment_issues: Vec::new(),
            pins: Default::default(),
            include_hand_placed: false,
        }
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
        .unwrap()
    }

    fn rel(&self, p: &Path) -> String {
        p.strip_prefix(&self.src)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/")
    }

    fn removed(&self, p: &Plan) -> Vec<String> {
        p.actions
            .iter()
            .filter_map(|a| match a {
                Action::RemoveEmptyDir { path } => Some(self.rel(path)),
                _ => None,
            })
            .collect()
    }

    fn created(&self, p: &Plan) -> Vec<String> {
        p.actions
            .iter()
            .filter_map(|a| match a {
                Action::CreateDir { path } => Some(self.rel(path)),
                _ => None,
            })
            .collect()
    }
}

fn fixed(_: &ScannedFile, _: Category) -> Option<(Date, DateSource)> {
    Some((date(2024, 3, 5), DateSource::Modified))
}

fn plan(r: &OrganizeRequest) -> (Plan, PlanReport) {
    organize_plan_with(r, &RealFs, SystemTime::now(), &fixed).unwrap()
}

#[test]
fn dest_equal_to_source_is_idempotent() {
    let mut w = world();
    for name in ["a.jpg", "b.pdf", "c.mp3", "d.zip"] {
        old_file(&w.src.join(name), name.as_bytes());
    }
    let (p, _) = plan(&w.req("by-type", false));
    assert_eq!(w.apply(&p).status, OperationStatus::Completed);

    let (p2, report) = plan(&w.req("by-type", false));
    assert!(p2.actions.is_empty(), "{:?}", p2.actions);
    let dirs = report
        .skipped
        .iter()
        .filter(|s| s.reason == SkipReason::Directory)
        .count();
    assert_eq!(dirs, 4);

    let (p3, report) = plan(&w.req("by-type", true));
    assert!(p3.actions.is_empty(), "{:?}", p3.actions);
    assert_eq!(report.already_placed, 4);
}

#[test]
fn ancestor_of_new_folder_is_not_removed() {
    let mut w = world();
    old_file(&w.src.join("2024/x/a.jpg"), b"a");
    let (p, _) = plan(&w.req("by-date", true));
    assert_eq!(w.created(&p), ["2024/03-March"]);
    assert_eq!(w.removed(&p), ["2024/x"]);
    assert_eq!(w.apply(&p).status, OperationStatus::Completed);
    assert!(w.src.join("2024/03-March/a.jpg").is_file());
}

#[test]
fn dest_inside_source_is_stable() {
    let mut w = world();
    let sorted = w.src.join("sorted");
    fs::create_dir(&sorted).unwrap();
    old_file(&w.src.join("a.jpg"), b"a");
    old_file(&w.src.join("old/b.pdf"), b"b");
    let mut r = w.req("by-type", true);
    r.dest = sorted;
    let (p, report) = plan(&r);
    assert!(!w.removed(&p).contains(&"sorted".to_owned()));
    assert_eq!(w.removed(&p), ["old"]);
    assert_eq!(report.removed_dirs.len(), 1);
    assert_eq!(w.apply(&p).status, OperationStatus::Completed);
    let (p2, _) = plan(&r);
    assert!(p2.actions.is_empty(), "{:?}", p2.actions);
}

#[test]
fn recursive_removes_emptied_folders_only() {
    let w = world();
    old_file(&w.src.join("old/a.pdf"), b"a");
    old_file(&w.src.join("old/deep/b.jpg"), b"b");
    old_file(&w.src.join("keep/c.pdf"), b"c");
    old_file(&w.src.join("keep/.hidden"), b"h");
    let (p, _) = plan(&w.req("by-type", true));
    assert_eq!(w.removed(&p), ["old/deep", "old"]);
    // RemoveEmptyDir actions come last.
    let first_remove = p
        .actions
        .iter()
        .position(|a| matches!(a, Action::RemoveEmptyDir { .. }))
        .unwrap();
    assert!(
        p.actions[first_remove..]
            .iter()
            .all(|a| matches!(a, Action::RemoveEmptyDir { .. }))
    );
}

#[test]
fn folder_with_in_use_file_is_kept() {
    let w = world();
    old_file(&w.src.join("dl/a.pdf"), b"a");
    old_file(&w.src.join("dl/b.pdf.part"), b"b");
    let (p, _) = plan(&w.req("by-type", true));
    assert!(w.removed(&p).is_empty(), "{:?}", w.removed(&p));
}

#[test]
fn folder_with_skipped_file_is_kept() {
    let w = world();
    old_file(&w.src.join("dl/a.jpg"), b"a");
    old_file(&w.src.join("dl/notes.txt"), b"n");
    let (p, _) = plan(&w.req("photos", true));
    assert!(w.removed(&p).is_empty(), "{:?}", w.removed(&p));
}

#[test]
fn apply_then_undo_restores_tree() {
    let mut w = world();
    old_file(&w.src.join("a.jpg"), b"a");
    old_file(&w.src.join("x/b.pdf"), b"b");
    old_file(&w.src.join("x/y/c.mp3"), b"c");
    let before = snapshot(&w.src);
    let (p, _) = plan(&w.req("by-type", true));
    assert_eq!(w.apply(&p).status, OperationStatus::Completed);
    assert_ne!(snapshot(&w.src), before);
    let undo = build_undo_plan(w.session.journal(), None).unwrap();
    assert_eq!(w.apply(&undo).status, OperationStatus::Completed);
    assert_eq!(snapshot(&w.src), before);
}

#[test]
fn spanish_folders_round_trip() {
    let mut w = world();
    old_file(&w.src.join("a.jpg"), b"a");
    old_file(&w.src.join("b.zip"), b"b");
    let mut r = w.req("downloads", false);
    r.lang = FolderLanguage::Es;
    let (p, _) = plan(&r);
    assert_eq!(w.apply(&p).status, OperationStatus::Completed);
    assert!(w.src.join("Imágenes/2024/a.jpg").is_file());
    assert!(w.src.join("Comprimidos/b.zip").is_file());
    let (p2, _) = plan(&r);
    assert!(p2.actions.is_empty());
    r.recursive = true;
    let (p3, report) = plan(&r);
    assert!(p3.actions.is_empty(), "{:?}", p3.actions);
    assert_eq!(report.already_placed, 2);
}

#[test]
fn existing_nfd_folder_is_reused() {
    let mut w = world();
    let nfd = "Ima\u{301}genes";
    fs::create_dir(w.src.join(nfd)).unwrap();
    old_file(&w.src.join("a.jpg"), b"a");
    let mut r = w.req("by-type", false);
    r.lang = FolderLanguage::Es;
    let (p, _) = plan(&r);
    assert!(w.created(&p).is_empty(), "{:?}", w.created(&p));
    assert_eq!(w.apply(&p).status, OperationStatus::Completed);
    let names: Vec<_> = fs::read_dir(&w.src)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names.len(), 1, "{names:?}");
    assert!(w.src.join(nfd).join("a.jpg").is_file());
}

#[test]
fn by_date_stays_put_after_touching_files() {
    let mut w = world();
    old_file(&w.src.join("a.jpg"), b"a");
    old_file(&w.src.join("b.pdf"), b"b");
    let (p, _) = plan(&w.req("by-date", false));
    assert_eq!(w.apply(&p).status, OperationStatus::Completed);
    let other_year = SystemTime::UNIX_EPOCH + Duration::from_secs(1_300_000_000);
    for name in ["a.jpg", "b.pdf"] {
        fs::File::options()
            .write(true)
            .open(w.src.join("2024/03-March").join(name))
            .unwrap()
            .set_modified(other_year)
            .unwrap();
    }
    let real_dates = |f: &ScannedFile, c: Category| {
        dirust_core::organize::date::effective_date(
            f,
            c,
            &jiff::tz::TimeZone::UTC,
            jiff::Timestamp::now(),
        )
    };
    let (p2, report) = organize_plan_with(
        &w.req("by-date", true),
        &RealFs,
        SystemTime::now(),
        &real_dates,
    )
    .unwrap();
    assert!(p2.actions.is_empty(), "{:?}", p2.actions);
    assert_eq!(report.already_placed, 2);
}

#[test]
#[ignore = "performance check; run with --release -- --ignored"]
fn plans_20k_files_quickly() {
    let w = world();
    for d in 0..20 {
        let dir = w.src.join(format!("d{d}"));
        fs::create_dir(&dir).unwrap();
        for i in 0..1000 {
            let path = dir.join(format!("d{d}-f{i}.txt"));
            fs::write(&path, b"").unwrap();
        }
    }
    let old = SystemTime::now() - Duration::from_secs(3600);
    for d in 0..20 {
        for i in 0..1000 {
            fs::File::options()
                .write(true)
                .open(w.src.join(format!("d{d}/d{d}-f{i}.txt")))
                .unwrap()
                .set_modified(old)
                .unwrap();
        }
    }
    let started = Instant::now();
    let (p, _) = plan(&w.req("by-type", true));
    let elapsed = started.elapsed();
    assert!(p.actions.len() > 20_000);
    eprintln!("planned {} actions in {elapsed:?}", p.actions.len());
    assert!(elapsed < Duration::from_secs(10), "{elapsed:?}");
}

#[test]
#[ignore = "performance check; run with --release -- --ignored"]
fn plans_many_folders_recursive_quickly() {
    let w = world();
    let old = SystemTime::now() - Duration::from_secs(3600);
    for d in 0..4000 {
        let dir = w.src.join(format!("d{d}"));
        fs::create_dir(&dir).unwrap();
        for i in 0..15 {
            let path = dir.join(format!("d{d}-f{i}.txt"));
            let file = fs::File::create(&path).unwrap();
            file.set_modified(old).unwrap();
        }
    }
    let started = Instant::now();
    let (p, report) = plan(&w.req("by-type", true));
    let elapsed = started.elapsed();
    eprintln!("planned {} actions in {elapsed:?}", p.actions.len());
    assert_eq!(report.removed_dirs.len(), 4000);
    assert!(elapsed < Duration::from_secs(5), "{elapsed:?}");
}

#[test]
fn planned_file_and_planned_folder_never_claim_one_path() {
    for jpg in ["a.jpg", "z.jpg"] {
        let mut w = world();
        let template = w.base.join("mixed.toml");
        fs::write(
            &template,
            "name = \"mixed\"\n[[rules]]\nmatch = { extensions = [\"jpg\"] }\npath = \"Photos/sub\"\n[fallback]\npath = \"Photos\"\n",
        )
        .unwrap();
        old_file(&w.src.join("sub"), b"plain file");
        old_file(&w.src.join(jpg), b"jpeg");
        let (p, report) = plan(&w.req(template.to_str().unwrap(), false));
        let r = w.apply(&p);
        assert_eq!(r.status, OperationStatus::Completed, "{jpg}: {r:#?}");
        // One of the two is held back, never both planned into a clash.
        assert_eq!(
            report
                .skipped
                .iter()
                .filter(|s| s.reason == SkipReason::TargetDirBlocked)
                .count()
                + moves_count(&p),
            2,
            "{jpg}"
        );
    }
}

fn moves_count(p: &Plan) -> usize {
    p.actions
        .iter()
        .filter(|a| matches!(a, Action::Move { .. }))
        .count()
}
