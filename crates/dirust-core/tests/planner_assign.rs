#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use common::old_file;
use dirust_core::classify::Category;
use dirust_core::execute::validate::validate;
use dirust_core::fsops::{FileSystem, RealFs};
use dirust_core::journal::Journal;
use dirust_core::names::FolderLanguage;
use dirust_core::organize::assign::{AssignIssue, Assignments};
use dirust_core::organize::date::DateSource;
use dirust_core::organize::report::{AssignReport, PlanReport, SkipReason};
use dirust_core::organize::scan::ScannedFile;
use dirust_core::organize::{OrganizeError, OrganizeRequest, organize_plan_with};
use dirust_core::paths::{AppDirs, ProtectedPaths};
use dirust_core::plan::{Action, Plan};
use dirust_core::template::store::TemplateStore;
use jiff::civil::{Date, date};

struct T {
    _dir: tempfile::TempDir,
    base: PathBuf,
    src: PathBuf,
}

fn world() -> T {
    let dir = tempfile::tempdir().unwrap();
    let base = RealFs.canonicalize(dir.path()).unwrap();
    let src = base.join("src");
    fs::create_dir(&src).unwrap();
    T {
        _dir: dir,
        base,
        src,
    }
}

fn req(t: &T, template: &str, assign: &str) -> OrganizeRequest {
    let store = TemplateStore::new(t.base.join("no-user-templates"));
    let (assignments, issues) = Assignments::parse(assign.as_bytes()).unwrap();
    OrganizeRequest {
        source: t.src.clone(),
        dest: t.src.clone(),
        template: store.load(template).unwrap(),
        template_label: template.to_owned(),
        vars: BTreeMap::new(),
        recursive: false,
        include_hidden: false,
        exclude: vec![],
        min_age: Duration::from_secs(60),
        lang: FolderLanguage::En,
        protected: ProtectedPaths::new(
            &t.base.join("home"),
            &AppDirs {
                config_dir: t.base.join("cfg"),
                data_dir: t.base.join("data"),
            },
        ),
        assignments: Some(assignments),
        assignment_issues: issues,
        pins: Default::default(),
        include_hand_placed: false,
    }
}

fn fixed(_: &ScannedFile, _: Category) -> Option<(Date, DateSource)> {
    Some((date(2024, 3, 5), DateSource::Modified))
}

fn run(r: &OrganizeRequest) -> Result<(Plan, PlanReport), OrganizeError> {
    organize_plan_with(r, &RealFs, SystemTime::now(), &fixed)
}

fn plan(r: &OrganizeRequest) -> (Plan, PlanReport) {
    run(r).unwrap()
}

fn issues(r: &OrganizeRequest) -> Vec<(&'static str, Option<String>)> {
    match run(r) {
        Err(OrganizeError::InvalidAssignments(issues)) => issues
            .into_iter()
            .map(|i: AssignIssue| (i.code, i.key))
            .collect(),
        other => panic!("expected invalid assignments, got {other:?}"),
    }
}

fn rel(t: &T, p: &Path) -> String {
    p.strip_prefix(&t.src)
        .unwrap()
        .to_string_lossy()
        .replace('\\', "/")
}

fn moves(t: &T, p: &Plan) -> Vec<(String, String, bool)> {
    p.actions
        .iter()
        .filter_map(|a| match a {
            Action::Move {
                from, to, pinned, ..
            } => Some((rel(t, from), rel(t, to), *pinned)),
            _ => None,
        })
        .collect()
}

fn assigned(r: &PlanReport) -> &AssignReport {
    r.assigned.as_ref().unwrap()
}

fn one(key: &str, value: &str) -> String {
    serde_json::json!({"version": 1, "assign": {key: value}}).to_string()
}

#[test]
fn assignment_places_leftover() {
    let t = world();
    old_file(&t.src.join("IMG_2041.jpg"), b"x");
    old_file(&t.src.join("notes.txt"), b"n");
    let (p, report) = plan(&req(&t, "photos", &one("IMG_2041.jpg", "Memories/Ana")));
    let got = moves(&t, &p);
    assert!(got.contains(&(
        "IMG_2041.jpg".to_owned(),
        "Memories/Ana/IMG_2041.jpg".to_owned(),
        true
    )));
    assert!(got.iter().filter(|m| m.2).count() == 1);
    let folder = report
        .folders
        .iter()
        .find(|f| f.path == Path::new("Memories/Ana"))
        .unwrap();
    assert!(folder.special);
    assert_eq!(assigned(&report).planned, 1);
    assert_eq!(assigned(&report).total, 1);
}

#[test]
fn assignment_overrides_rule_and_shape() {
    let t = world();
    old_file(&t.src.join("2024/IMG_5.jpg"), b"x");
    let mut r = req(&t, "by-date", &one("2024/IMG_5.jpg", "Memories/X"));
    r.recursive = true;
    let (p, report) = plan(&r);
    assert_eq!(
        moves(&t, &p),
        [(
            "2024/IMG_5.jpg".to_owned(),
            "Memories/X/IMG_5.jpg".to_owned(),
            true
        )]
    );
    assert_eq!(assigned(&report).overrides, 1);
    assert_eq!(report.rule_counts.iter().sum::<usize>(), 0);
}

#[test]
fn assignment_to_current_folder_is_placed() {
    let t = world();
    old_file(&t.src.join("Memories/a.jpg"), b"x");
    let mut r = req(&t, "by-type", &one("Memories/a.jpg", "memories"));
    r.recursive = true;
    let (p, report) = plan(&r);
    let pins: Vec<&Action> = p
        .actions
        .iter()
        .filter(|a| matches!(a, Action::Pin { .. }))
        .collect();
    assert_eq!(pins.len(), 1, "{:?}", p.actions);
    assert!(moves(&t, &p).is_empty());
    assert_eq!(assigned(&report).already_placed, 1);
    assert_eq!(p.summary().pins, 1);
    assert!(p.has_pinned_moves());
}

#[test]
fn assigned_accounting_holds() {
    let t = world();
    old_file(&t.src.join("plan.jpg"), b"p");
    old_file(&t.src.join("Keep/placed.jpg"), b"k");
    old_file(&t.src.join("dup.jpg"), b"same");
    old_file(&t.src.join("Dups/dup.jpg"), b"same");
    fs::write(t.src.join("busy.jpg"), b"b").unwrap(); // mtime now: in use
    let json = serde_json::json!({"version": 1, "assign": {
        "plan.jpg": "A",
        "Keep/placed.jpg": "Keep",
        "dup.jpg": "Dups",
        "busy.jpg": "A",
    }})
    .to_string();
    let mut r = req(&t, "by-type", &json);
    r.recursive = true;
    let (_, report) = plan(&r);
    let a = assigned(&report);
    assert_eq!(a.total, 4);
    assert_eq!(a.total, a.planned + a.already_placed + a.skipped.len());
    assert_eq!((a.planned, a.already_placed), (1, 1));
    let reasons: Vec<(&str, SkipReason)> = a
        .skipped
        .iter()
        .map(|s| (s.key.as_str(), s.reason))
        .collect();
    assert_eq!(
        reasons,
        [
            ("busy.jpg", SkipReason::InUse),
            ("dup.jpg", SkipReason::DuplicateAtDestination)
        ]
    );
}

#[test]
fn dotdot_key_is_not_found_without_disk_access() {
    let t = world();
    old_file(&t.base.join("outside.txt"), b"x");
    for key in ["../outside.txt", "./a.txt", "/abs.txt", "", "a//b", "C:x"] {
        let mut r = req(&t, "by-type", &one(key, "A"));
        r.recursive = true;
        assert_eq!(issues(&r), [("not_found", Some(key.to_owned()))], "{key:?}");
    }
}

#[test]
fn wrong_case_key_is_not_found() {
    let t = world();
    old_file(&t.src.join("IMG.jpg"), b"x");
    assert_eq!(
        issues(&req(&t, "by-type", &one("img.JPG", "A"))),
        [("not_found", Some("img.JPG".to_owned()))]
    );
}

#[test]
fn key_naming_top_folder_is_not_a_file() {
    let t = world();
    fs::create_dir(t.src.join("Photos")).unwrap();
    assert_eq!(
        issues(&req(&t, "by-type", &one("Photos", "A"))),
        [("not_a_file", Some("Photos".to_owned()))]
    );
}

#[test]
fn missing_key_is_not_found() {
    let t = world();
    let got = issues(&req(&t, "by-type", &one("nope.jpg", "A")));
    assert_eq!(got, [("not_found", Some("nope.jpg".to_owned()))]);
}

#[test]
fn nested_key_without_recursive_is_not_found() {
    let t = world();
    old_file(&t.src.join("sub/a.jpg"), b"x");
    assert_eq!(
        issues(&req(&t, "by-type", &one("sub/a.jpg", "A"))),
        [("not_found", Some("sub/a.jpg".to_owned()))]
    );
}

#[test]
fn folder_key_is_not_a_file() {
    let t = world();
    old_file(&t.src.join("sub/a.jpg"), b"x");
    let mut r = req(&t, "by-type", &one("sub", "A"));
    r.recursive = true;
    assert_eq!(issues(&r), [("not_a_file", Some("sub".to_owned()))]);
}

#[test]
fn in_use_assigned_file_is_reported_skipped() {
    let t = world();
    fs::write(t.src.join("a.jpg"), b"x").unwrap();
    let (p, report) = plan(&req(&t, "by-type", &one("a.jpg", "A")));
    assert!(moves(&t, &p).is_empty());
    let a = assigned(&report);
    assert_eq!(a.skipped.len(), 1);
    assert_eq!(
        (a.skipped[0].key.as_str(), a.skipped[0].reason),
        ("a.jpg", SkipReason::InUse)
    );
}

#[test]
fn key_under_opaque_folder_is_skipped() {
    let t = world();
    fs::create_dir_all(t.src.join("proj/.git")).unwrap();
    old_file(&t.src.join("proj/a.txt"), b"x");
    let mut r = req(&t, "by-type", &one("proj/a.txt", "A"));
    r.recursive = true;
    let (_, report) = plan(&r);
    let a = assigned(&report);
    assert_eq!(a.skipped.len(), 1);
    assert_eq!(a.skipped[0].reason, SkipReason::OpaqueDir);
}

#[test]
fn hidden_file_key_is_excluded() {
    let t = world();
    old_file(&t.src.join(".hidden.txt"), b"x");
    let (_, report) = plan(&req(&t, "by-type", &one(".hidden.txt", "A")));
    let a = assigned(&report);
    assert_eq!(a.skipped.len(), 1);
    assert_eq!(a.skipped[0].reason, SkipReason::Excluded);
}

#[test]
fn assignment_into_existing_project_is_invalid_target() {
    let t = world();
    fs::create_dir_all(t.src.join("Work/.git")).unwrap();
    old_file(&t.src.join("a.txt"), b"x");
    assert_eq!(
        issues(&req(&t, "by-type", &one("a.txt", "Work/Docs"))),
        [("invalid_target", Some("a.txt".to_owned()))]
    );
}

#[test]
fn parse_issues_and_key_issues_come_together() {
    let t = world();
    let json =
        serde_json::json!({"version": 1, "assign": {"x.jpg": "..", "y.jpg": "A"}}).to_string();
    let got = issues(&req(&t, "by-type", &json));
    assert_eq!(
        got,
        [
            ("invalid_target", Some("x.jpg".to_owned())),
            ("not_found", Some("y.jpg".to_owned()))
        ]
    );
}

#[cfg(target_os = "linux")]
#[test]
fn ambiguous_nfc_files() {
    let t = world();
    old_file(&t.src.join("\u{1EAD}.jpg"), b"1");
    old_file(&t.src.join("a\u{323}\u{302}.jpg"), b"2");
    let got = issues(&req(&t, "by-type", &one("a\u{302}\u{323}.jpg", "A")));
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].0, "ambiguous_key");
    let (p, _) = plan(&req(&t, "by-type", &one("a\u{323}\u{302}.jpg", "A")));
    let pinned: Vec<_> = moves(&t, &p).into_iter().filter(|m| m.2).collect();
    assert_eq!(pinned.len(), 1);
    assert_eq!(pinned[0].0, "a\u{323}\u{302}.jpg");
}

#[test]
fn plan_with_pins_round_trips_json() {
    let t = world();
    old_file(&t.src.join("a.jpg"), b"x");
    old_file(&t.src.join("b.jpg"), b"y");
    let (p, _) = plan(&req(&t, "by-type", &one("a.jpg", "Mine")));
    let json = p.to_json().unwrap();
    assert_eq!(json.matches("\"pinned\": true").count(), 1, "{json}");
    assert!(!json.contains("\"pinned\": false"));
    assert_eq!(Plan::from_json(&json).unwrap(), p);
    let journal = Journal::open_in_memory().unwrap();
    let protected = ProtectedPaths::new(
        &t.base.join("home"),
        &AppDirs {
            config_dir: t.base.join("cfg"),
            data_dir: t.base.join("data"),
        },
    );
    validate(&p, &protected, &journal, &RealFs).unwrap();
}
