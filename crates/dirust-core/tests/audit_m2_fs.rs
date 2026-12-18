#![allow(clippy::unwrap_used, clippy::expect_used)]
#![cfg(unix)]
//! Auditor (M2 Task 12): filesystem hostility around `organize`.
//!
//! Plan with the real planner, then change the world before applying:
//! a file replaced by a directory, a read-only destination, a target folder
//! created by someone else, symlinks (loops, folders pointing outside dest),
//! paths at the 4096-byte limit, and `-R` folder removal edge cases.

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, SystemTime};

use common::{old_file, snapshot};
use dirust_core::classify::Category;
use dirust_core::execute::{ApplyContext, ApplyError, ApplyReport, apply};
use dirust_core::fsops::{FileSystem, RealFs};
use dirust_core::journal::OperationStatus;
use dirust_core::names::FolderLanguage;
use dirust_core::organize::date::DateSource;
use dirust_core::organize::report::{PlanReport, SkipReason};
use dirust_core::organize::scan::ScannedFile;
use dirust_core::organize::{OrganizeError, OrganizeRequest, organize_plan_with};
use dirust_core::paths::{AppDirs, ProtectedPaths};
use dirust_core::plan::{Action, Plan};
use dirust_core::progress::{CancelToken, NoProgress};
use dirust_core::session::Session;
use dirust_core::template::store::TemplateStore;
use dirust_core::undo::build_undo_plan;
use jiff::civil::{Date, date};

fn fixed_date(_file: &ScannedFile, _c: Category) -> Option<(Date, DateSource)> {
    Some((date(2024, 3, 9), DateSource::Modified))
}

struct W {
    _dir: tempfile::TempDir,
    base: PathBuf,
    src: PathBuf,
    protected: ProtectedPaths,
    session: Session,
}

impl W {
    fn new() -> W {
        let dir = tempfile::tempdir().unwrap();
        let base = RealFs.canonicalize(dir.path()).unwrap();
        let src = base.join("src");
        fs::create_dir(&src).unwrap();
        fs::create_dir(base.join("data")).unwrap();
        let protected = ProtectedPaths::new(
            &base.join("home"),
            &AppDirs {
                config_dir: base.join("cfg"),
                data_dir: base.join("data"),
            },
        );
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
            exclude: vec![".git".to_owned(), "node_modules".to_owned()],
            min_age: Duration::from_secs(60),
            lang: FolderLanguage::En,
            protected: self.protected.clone(),
            assignments: None,
            assignment_issues: Vec::new(),
            pins: Default::default(),
            include_hand_placed: false,
        }
    }

    fn plan_req(&self, req: &OrganizeRequest) -> (Plan, PlanReport) {
        organize_plan_with(req, &RealFs, SystemTime::now(), &fixed_date).unwrap()
    }

    fn plan(&self, template: &str, recursive: bool) -> (Plan, PlanReport) {
        self.plan_req(&self.req(template, recursive))
    }

    fn try_apply(&mut self, plan: &Plan) -> Result<ApplyReport, ApplyError> {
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
    }

    fn apply(&mut self, plan: &Plan) -> ApplyReport {
        self.try_apply(plan)
            .unwrap_or_else(|e| panic!("apply rejected the plan: {e}\n{plan:#?}"))
    }
}

fn moves(plan: &Plan) -> Vec<(PathBuf, PathBuf)> {
    plan.actions
        .iter()
        .filter_map(|a| match a {
            Action::Move { from, to, .. } => Some((from.clone(), to.clone())),
            _ => None,
        })
        .collect()
}

fn removed(plan: &Plan) -> Vec<PathBuf> {
    plan.actions
        .iter()
        .filter_map(|a| match a {
            Action::RemoveEmptyDir { path } => Some(path.clone()),
            _ => None,
        })
        .collect()
}

fn reason_of(report: &PlanReport, path: &Path) -> Option<SkipReason> {
    report
        .skipped
        .iter()
        .find(|s| s.path == path)
        .map(|s| s.reason)
}

fn read(p: &Path) -> Vec<u8> {
    fs::read(p).unwrap()
}

// ------------------------------------------------ changes between plan and apply

#[test]
fn file_replaced_by_a_directory_between_plan_and_apply() {
    let mut w = W::new();
    old_file(&w.src.join("a.jpg"), b"jpeg");
    old_file(&w.src.join("b.pdf"), b"pdf!");
    let (plan, _) = w.plan("by-type", false);
    assert_eq!(moves(&plan).len(), 2);
    fs::remove_file(w.src.join("a.jpg")).unwrap();
    fs::create_dir(w.src.join("a.jpg")).unwrap();
    fs::write(w.src.join("a.jpg/inner.txt"), b"keep me").unwrap();

    let outcome = w.try_apply(&plan);
    // Either the whole plan is refused as stale, or that move is skipped;
    // the directory is never moved and its content is intact.
    if let Ok(report) = &outcome {
        assert_ne!(report.status, OperationStatus::Completed, "{report:#?}");
    }
    assert_eq!(read(&w.src.join("a.jpg/inner.txt")), b"keep me");
    assert!(!w.src.join("Images/a.jpg").exists());
}

#[test]
fn read_only_destination_folder_loses_nothing() {
    let mut w = W::new();
    let dest = w.base.join("dest");
    fs::create_dir(&dest).unwrap();
    old_file(&w.src.join("a.jpg"), b"jpeg");
    old_file(&w.src.join("b.pdf"), b"pdf!");
    let mut req = w.req("by-type", false);
    req.dest = dest.clone();
    let (plan, _) = w.plan_req(&req);
    assert_eq!(moves(&plan).len(), 2);
    fs::set_permissions(&dest, fs::Permissions::from_mode(0o555)).unwrap();

    let outcome = w.try_apply(&plan);
    fs::set_permissions(&dest, fs::Permissions::from_mode(0o755)).unwrap();
    if let Ok(report) = &outcome {
        assert_ne!(report.status, OperationStatus::Completed);
    }
    assert_eq!(read(&w.src.join("a.jpg")), b"jpeg");
    assert_eq!(read(&w.src.join("b.pdf")), b"pdf!");
}

#[test]
fn read_only_existing_target_folder_loses_nothing() {
    let mut w = W::new();
    fs::create_dir(w.src.join("Images")).unwrap();
    old_file(&w.src.join("a.jpg"), b"jpeg");
    let (plan, _) = w.plan("by-type", false);
    assert_eq!(moves(&plan).len(), 1);
    fs::set_permissions(w.src.join("Images"), fs::Permissions::from_mode(0o555)).unwrap();
    let outcome = w.try_apply(&plan);
    fs::set_permissions(w.src.join("Images"), fs::Permissions::from_mode(0o755)).unwrap();
    if let Ok(report) = &outcome {
        assert_ne!(report.status, OperationStatus::Completed);
    }
    assert_eq!(read(&w.src.join("a.jpg")), b"jpeg");
}

#[test]
fn target_folder_and_file_created_by_another_process_before_apply() {
    let mut w = W::new();
    old_file(&w.src.join("a.jpg"), b"mine");
    let (plan, _) = w.plan("by-type", false);
    assert!(
        plan.actions
            .iter()
            .any(|a| matches!(a, Action::CreateDir { path } if path.ends_with("Images")))
    );
    // Another process creates the folder and a file with the same name.
    fs::create_dir(w.src.join("Images")).unwrap();
    fs::write(w.src.join("Images/a.jpg"), b"theirs").unwrap();

    let _ = w.try_apply(&plan);
    assert_eq!(read(&w.src.join("Images/a.jpg")), b"theirs", "overwritten");
    assert_eq!(read(&w.src.join("a.jpg")), b"mine", "source lost");
}

#[test]
fn target_folder_name_taken_by_a_file_before_apply() {
    let mut w = W::new();
    old_file(&w.src.join("a.jpg"), b"mine");
    let (plan, _) = w.plan("by-type", false);
    fs::write(w.src.join("Images"), b"a file now").unwrap();
    let outcome = w.try_apply(&plan);
    if let Ok(report) = &outcome {
        assert_ne!(report.status, OperationStatus::Completed);
    }
    assert_eq!(read(&w.src.join("Images")), b"a file now");
    assert_eq!(read(&w.src.join("a.jpg")), b"mine");
}

#[test]
fn target_folder_replaced_by_symlink_to_outside_before_apply() {
    let mut w = W::new();
    let outside = w.base.join("outside");
    fs::create_dir(&outside).unwrap();
    old_file(&w.src.join("a.jpg"), b"mine");
    let (plan, _) = w.plan("by-type", false);
    symlink(&outside, w.src.join("Images")).unwrap();
    let _ = w.try_apply(&plan);
    assert!(
        fs::read_dir(&outside).unwrap().next().is_none(),
        "a file left dest through a symlink created after planning"
    );
    assert_eq!(read(&w.src.join("a.jpg")), b"mine");
}

// ------------------------------------------------ symlinks at plan time

#[test]
fn symlink_loops_inside_the_source_with_recursive() {
    let mut w = W::new();
    old_file(&w.src.join("d/a.jpg"), b"jpeg");
    symlink(&w.src, w.src.join("loop")).unwrap();
    symlink("..", w.src.join("d/up")).unwrap();
    symlink("self", w.src.join("self")).unwrap();
    symlink("d/../loop/d", w.src.join("zig")).unwrap();
    let src = w.src.clone();
    let req = w.req("by-type", true);
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(organize_plan_with(&req, &RealFs, SystemTime::now(), &fixed_date).unwrap());
    });
    let (plan, report) = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("planning with symlink loops hung or panicked");
    for link in ["loop", "d/up", "self", "zig"] {
        assert_eq!(
            reason_of(&report, &src.join(link)),
            Some(SkipReason::NotARegularFile),
            "{link}"
        );
    }
    assert_eq!(moves(&plan).len(), 1);
    // `d` still holds the `up` link, so it must not be removed.
    assert!(removed(&plan).is_empty(), "{:?}", removed(&plan));
    assert_eq!(w.apply(&plan).status, OperationStatus::Completed);
    for link in ["loop", "d/up", "self", "zig"] {
        assert!(
            src.join(link)
                .symlink_metadata()
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }
}

#[test]
fn images_folder_that_is_a_symlink_to_outside_dest_is_never_used() {
    for name in ["Images", "images", "IMAGES"] {
        let mut w = W::new();
        let outside = w.base.join("outside");
        fs::create_dir(&outside).unwrap();
        symlink(&outside, w.src.join(name)).unwrap();
        old_file(&w.src.join("a.jpg"), b"jpeg");
        let (plan, report) = w.plan("by-type", false);
        assert!(
            moves(&plan).is_empty()
                || moves(&plan)
                    .iter()
                    .all(|(_, to)| !to.starts_with(w.src.join(name))),
            "{name}: {plan:#?}"
        );
        assert_eq!(
            reason_of(&report, &w.src.join("a.jpg")),
            Some(SkipReason::TargetDirBlocked),
            "{name}"
        );
        let _ = w.try_apply(&plan);
        assert!(fs::read_dir(&outside).unwrap().next().is_none(), "{name}");
        assert_eq!(read(&w.src.join("a.jpg")), b"jpeg");
    }
}

#[test]
fn nested_year_folder_symlink_to_outside_is_never_used() {
    let mut w = W::new();
    let outside = w.base.join("outside");
    fs::create_dir(&outside).unwrap();
    fs::create_dir(w.src.join("Images")).unwrap();
    symlink(&outside, w.src.join("Images/2024")).unwrap();
    old_file(&w.src.join("a.jpg"), b"jpeg");
    let (plan, _) = w.plan("downloads", false);
    let _ = w.try_apply(&plan);
    assert!(fs::read_dir(&outside).unwrap().next().is_none());
    assert!(w.src.join("a.jpg").exists());
}

#[test]
fn dest_given_as_a_symlink_is_resolved_once() {
    let mut w = W::new();
    let real = w.base.join("real-dest");
    fs::create_dir(&real).unwrap();
    symlink(&real, w.base.join("link-dest")).unwrap();
    old_file(&w.src.join("a.jpg"), b"jpeg");
    let mut req = w.req("by-type", false);
    req.dest = w.base.join("link-dest");
    let (plan, report) = w.plan_req(&req);
    assert_eq!(report.dest, real);
    assert_eq!(w.apply(&plan).status, OperationStatus::Completed);
    assert_eq!(read(&real.join("Images/a.jpg")), b"jpeg");
}

// ------------------------------------------------ long paths

/// Nested folders of 200-byte names under `base` until the path has about
/// `len` bytes.
#[cfg(target_os = "linux")]
fn deep_dir(base: &Path, len: usize) -> PathBuf {
    let mut p = base.to_path_buf();
    while p.as_os_str().len() + 201 < len {
        p.push("d".repeat(200));
    }
    let rest = len - p.as_os_str().len() - 1;
    if rest > 0 {
        p.push("e".repeat(rest));
    }
    fs::create_dir_all(&p).unwrap();
    p
}

// Linux only: macOS PATH_MAX is 1024, so these paths cannot exist there.
#[test]
#[cfg(target_os = "linux")]
fn source_file_at_a_4000_byte_path_moves_and_undoes() {
    let mut w = W::new();
    let deep = deep_dir(&w.src, 4000);
    let file = deep.join("a.jpg");
    old_file(&file, b"jpeg");
    let before = snapshot(&w.src);
    let (plan, _) = w.plan("by-type", true);
    assert_eq!(moves(&plan).len(), 1);
    assert_eq!(w.apply(&plan).status, OperationStatus::Completed);
    assert_eq!(read(&w.src.join("Images/a.jpg")), b"jpeg");
    let undo = build_undo_plan(w.session.journal(), None).unwrap();
    assert_eq!(w.apply(&undo).status, OperationStatus::Completed);
    assert_eq!(before, snapshot(&w.src));
}

/// A target of exactly 4096 bytes cannot be created on Linux (PATH_MAX
/// counts the NUL). The planner must skip it as `path_too_long` instead of
/// producing a plan that fails at apply (spec §7.5).
#[test]
#[cfg(target_os = "linux")]
fn target_of_4096_bytes_is_skipped_not_failed_at_apply() {
    // The dest folder itself (total - 13 bytes) must be creatable: <= 4095.
    for total in [4095usize, 4096, 4097, 4103] {
        let mut w = W::new();
        let name = "a.jpg";
        let suffix = format!("/Images/{name}").len();
        let dest = deep_dir(&w.base.join("dest"), total - suffix);
        assert_eq!(dest.join("Images").join(name).as_os_str().len(), total);
        old_file(&w.src.join(name), b"jpeg");
        let mut req = w.req("by-type", false);
        req.dest = dest.clone();
        let (plan, report) = w.plan_req(&req);
        if moves(&plan).is_empty() {
            assert_eq!(
                reason_of(&report, &w.src.join(name)),
                Some(SkipReason::PathTooLong),
                "target length {total}"
            );
            continue;
        }
        let outcome = w.try_apply(&plan);
        match outcome {
            Ok(report) => assert_eq!(
                report.status,
                OperationStatus::Completed,
                "target length {total}: planned but failed at apply: {report:#?}"
            ),
            Err(e) => panic!("target length {total}: planned but apply refused: {e}"),
        }
        assert_eq!(read(&dest.join("Images").join(name)), b"jpeg");
    }
}

// ------------------------------------------------ -R folder removal

/// Spec §7.5: `RemoveEmptyDir` is for a folder that *becomes* empty through
/// planned moves. A folder that was already empty is the user's and stays.
#[test]
fn recursive_never_removes_a_folder_that_was_already_empty() {
    let w = W::new();
    fs::create_dir_all(w.src.join("empty/inner")).unwrap();
    fs::create_dir(w.src.join("Images")).unwrap();
    old_file(&w.src.join("notes.txt"), b"txt");
    let (plan, _) = w.plan("by-type", true);
    let removed = removed(&plan);
    assert!(
        removed.is_empty(),
        "pre-existing empty folders planned for removal: {removed:?}"
    );
}

#[test]
fn recursive_with_nothing_to_move_plans_nothing() {
    let w = W::new();
    fs::create_dir(w.src.join("empty")).unwrap();
    fs::create_dir(w.src.join("Documents")).unwrap();
    old_file(&w.src.join("Documents/a.pdf"), b"pdf");
    let (plan, _) = w.plan("by-type", true);
    assert!(plan.actions.is_empty(), "{:#?}", plan.actions);
}

/// Review focus 3: a folder holding only hidden, excluded or in-use entries
/// next to a file that moves out must not be removed.
#[test]
fn recursive_keeps_folders_with_hidden_excluded_or_in_use_entries() {
    let w = W::new();
    old_file(&w.src.join("h/a.jpg"), b"1");
    old_file(&w.src.join("h/.hidden"), b"h");
    old_file(&w.src.join("x/b.jpg"), b"22");
    fs::create_dir_all(w.src.join("x/node_modules")).unwrap();
    old_file(&w.src.join("p/c.jpg"), b"333");
    old_file(&w.src.join("p/d.zip.crdownload"), b"partial");
    old_file(&w.src.join("r/e.jpg"), b"4444");
    fs::write(w.src.join("r/fresh.txt"), b"just written").unwrap();
    old_file(&w.src.join("f/g.pdf"), b"55555");
    old_file(&w.src.join("f/g.pdf.part"), b"ff");
    old_file(&w.src.join("t/.dirust-tmp-x"), b"tmp");
    old_file(&w.src.join("t/i.jpg"), b"666666");
    let (plan, report) = w.plan("by-type", true);
    assert!(removed(&plan).is_empty(), "{:?}", removed(&plan));
    // The in-progress ones stay as in_use.
    for p in [
        "p/d.zip.crdownload",
        "r/fresh.txt",
        "f/g.pdf",
        "f/g.pdf.part",
    ] {
        assert_eq!(
            reason_of(&report, &w.src.join(p)),
            Some(SkipReason::InUse),
            "{p}"
        );
    }
}

#[test]
fn opaque_folders_and_bundles_are_never_entered() {
    let w = W::new();
    old_file(&w.src.join("proj/Cargo.toml"), b"[package]");
    old_file(&w.src.join("proj/logo.png"), b"png");
    old_file(&w.src.join("repo/.git/HEAD"), b"ref");
    old_file(&w.src.join("repo/a.pdf"), b"pdf");
    old_file(&w.src.join("Thing.APP/Contents/x.jpg"), b"jpg");
    old_file(&w.src.join("sol/x.SLN"), b"sln");
    old_file(&w.src.join("sol/y.jpg"), b"jpg2");
    old_file(&w.src.join("ok/z.jpg"), b"jpg3");
    let (plan, _) = w.plan("by-type", true);
    let m = moves(&plan);
    assert_eq!(m.len(), 1, "{m:#?}");
    assert!(m[0].0.ends_with("ok/z.jpg"));
}

#[test]
fn source_that_is_a_project_is_refused() {
    for marker in ["Cargo.toml", ".git", "Makefile", "My.sln", "package.json"] {
        let w = W::new();
        old_file(&w.src.join(marker), b"x");
        old_file(&w.src.join("a.jpg"), b"jpeg");
        let r = organize_plan_with(
            &w.req("by-type", false),
            &RealFs,
            SystemTime::now(),
            &fixed_date,
        );
        assert!(
            matches!(r, Err(OrganizeError::RootIsProject { .. })),
            "{marker}: {:?}",
            r.map(|(p, _)| p.actions.len())
        );
    }
}

// ------------------------------------------------ blocked targets, links

#[test]
fn a_file_where_a_folder_must_go_is_skipped_and_kept() {
    let mut w = W::new();
    old_file(&w.src.join("Images"), b"i am a file");
    old_file(&w.src.join("a.jpg"), b"jpeg");
    let (plan, report) = w.plan("by-type", false);
    assert_eq!(
        reason_of(&report, &w.src.join("a.jpg")),
        Some(SkipReason::TargetDirBlocked)
    );
    assert_eq!(w.apply(&plan).status, OperationStatus::Completed);
    assert_eq!(read(&w.src.join("a.jpg")), b"jpeg");
    assert_eq!(read(&w.src.join("Other/Images")), b"i am a file");
}

#[test]
fn hard_links_are_never_duplicated_or_lost() {
    let mut w = W::new();
    old_file(&w.src.join("x/a.jpg"), b"same inode");
    fs::create_dir(w.src.join("y")).unwrap();
    fs::hard_link(w.src.join("x/a.jpg"), w.src.join("y/a.jpg")).unwrap();
    fs::create_dir(w.src.join("Images")).unwrap();
    fs::hard_link(w.src.join("x/a.jpg"), w.src.join("Images/a.jpg")).unwrap();
    let (plan, report) = w.plan("by-type", true);
    assert!(
        moves(&plan).is_empty(),
        "{:#?} {:#?}",
        plan.actions,
        report.skipped
    );
    w.apply(&plan);
    for p in ["x/a.jpg", "y/a.jpg", "Images/a.jpg"] {
        assert_eq!(read(&w.src.join(p)), b"same inode");
    }
}

/// An unreadable subfolder is reported and the scan continues.
#[test]
fn unreadable_subfolder_is_reported_and_kept() {
    let w = W::new();
    old_file(&w.src.join("locked/a.jpg"), b"jpeg");
    old_file(&w.src.join("open/b.jpg"), b"jpeg2");
    fs::set_permissions(w.src.join("locked"), fs::Permissions::from_mode(0o000)).unwrap();
    let r = organize_plan_with(
        &w.req("by-type", true),
        &RealFs,
        SystemTime::now(),
        &fixed_date,
    );
    fs::set_permissions(w.src.join("locked"), fs::Permissions::from_mode(0o755)).unwrap();
    let (plan, report) = r.unwrap();
    assert_eq!(
        reason_of(&report, &w.src.join("locked")),
        Some(SkipReason::Unreadable)
    );
    assert_eq!(moves(&plan).len(), 1);
    assert!(!removed(&plan).contains(&w.src.join("locked")));
}
