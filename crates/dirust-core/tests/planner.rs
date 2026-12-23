#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime};

use common::old_file;
use dirust_core::classify::Category;
use dirust_core::execute::validate::validate;
use dirust_core::fsops::{FileSystem, RealFs};
use dirust_core::journal::Journal;
use dirust_core::names::FolderLanguage;
use dirust_core::organize::date::DateSource;
use dirust_core::organize::report::{PlanReport, SkipReason};
use dirust_core::organize::scan::ScannedFile;
use dirust_core::organize::{OrganizeError, OrganizeRequest, organize_plan_with};
use dirust_core::paths::{AppDirs, ProtectedPaths};
use dirust_core::plan::{Action, OperationKind, Plan};
use dirust_core::template::parse_template;
use dirust_core::template::store::TemplateStore;
use jiff::civil::{Date, date};

pub struct T {
    _dir: tempfile::TempDir,
    pub base: PathBuf,
    pub src: PathBuf,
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

fn protected(base: &Path) -> ProtectedPaths {
    ProtectedPaths::new(
        &base.join("home"),
        &AppDirs {
            config_dir: base.join("cfg"),
            data_dir: base.join("data"),
        },
    )
}

fn req(t: &T, dest: &Path, template: &str, lang: FolderLanguage) -> OrganizeRequest {
    let store = TemplateStore::new(t.base.join("no-user-templates"));
    OrganizeRequest {
        source: t.src.clone(),
        dest: dest.to_path_buf(),
        template: store.load(template).unwrap(),
        template_label: template.to_owned(),
        vars: BTreeMap::new(),
        recursive: false,
        include_hidden: false,
        exclude: vec![],
        min_age: Duration::from_secs(60),
        lang,
        protected: protected(&t.base),
        assignments: None,
        assignment_issues: Vec::new(),
        pins: Default::default(),
        include_hand_placed: false,
    }
}

fn fixed(_: &ScannedFile, _: Category) -> Option<(Date, DateSource)> {
    Some((date(2024, 3, 5), DateSource::Modified))
}

fn plan(r: &OrganizeRequest) -> (Plan, PlanReport) {
    organize_plan_with(r, &RealFs, SystemTime::now(), &fixed).unwrap()
}

fn moves(t: &T, p: &Plan) -> Vec<(String, String)> {
    p.actions
        .iter()
        .filter_map(|a| match a {
            Action::Move { from, to, .. } => Some((rel(t, from), rel(t, to))),
            _ => None,
        })
        .collect()
}

fn creates(t: &T, p: &Plan) -> Vec<String> {
    p.actions
        .iter()
        .filter_map(|a| match a {
            Action::CreateDir { path } => Some(rel(t, path)),
            _ => None,
        })
        .collect()
}

fn rel(t: &T, p: &Path) -> String {
    p.strip_prefix(&t.src)
        .unwrap()
        .to_string_lossy()
        .replace('\\', "/")
}

fn skips(t: &T, r: &PlanReport) -> Vec<(String, SkipReason)> {
    r.skipped
        .iter()
        .map(|s| (rel(t, &s.path), s.reason))
        .collect()
}

fn mv(a: &str, b: &str) -> (String, String) {
    (a.to_owned(), b.to_owned())
}

#[test]
fn by_type_plans_moves_and_dirs() {
    let t = world();
    old_file(&t.src.join("a.jpg"), b"a");
    old_file(&t.src.join("b.pdf"), b"b");
    let r = req(&t, &t.src, "by-type", FolderLanguage::En);
    let (p, report) = plan(&r);
    assert_eq!(p.kind, OperationKind::Organize);
    assert_eq!(p.roots, std::slice::from_ref(&t.src));
    assert_eq!(p.dest.as_deref(), Some(t.src.as_path()));
    let kinds: Vec<_> = p
        .actions
        .iter()
        .map(|a| match a {
            Action::CreateDir { path } => format!("mkdir {}", rel(&t, path)),
            Action::Move { from, to, .. } => format!("mv {} {}", rel(&t, from), rel(&t, to)),
            _ => "other".to_owned(),
        })
        .collect();
    assert_eq!(
        kinds,
        [
            "mkdir Images",
            "mkdir Documents",
            "mv a.jpg Images/a.jpg",
            "mv b.pdf Documents/b.pdf"
        ]
    );
    let folders: Vec<_> = report
        .folders
        .iter()
        .map(|f| (f.path.to_string_lossy().into_owned(), f.files, f.new))
        .collect();
    assert_eq!(
        folders,
        [
            ("Documents".to_owned(), 1, true),
            ("Images".to_owned(), 1, true)
        ]
    );
    assert_eq!(report.template, "by-type");
    assert_eq!(report.already_placed, 0);
    assert_eq!(report.folders[0].examples, ["b.pdf"]);
}

#[test]
fn already_placed_files_are_untouched() {
    let t = world();
    old_file(&t.src.join("Images/x.jpg"), b"x");
    let mut r = req(&t, &t.src, "by-type", FolderLanguage::En);
    r.recursive = true;
    let (p, report) = plan(&r);
    assert!(p.actions.is_empty(), "{:?}", p.actions);
    assert_eq!(report.already_placed, 1);
}

#[test]
fn date_folder_of_any_value_counts_as_placed() {
    let t = world();
    old_file(&t.src.join("2019/11-November/x.jpg"), b"x");
    let mut r = req(&t, &t.src, "by-date", FolderLanguage::En);
    r.recursive = true;
    let calls = AtomicUsize::new(0);
    let counting = |_: &ScannedFile, _: Category| {
        calls.fetch_add(1, Ordering::Relaxed);
        Some((date(2024, 3, 5), DateSource::Modified))
    };
    let (p, report) = organize_plan_with(&r, &RealFs, SystemTime::now(), &counting).unwrap();
    assert!(p.actions.is_empty(), "{:?}", p.actions);
    assert_eq!(report.already_placed, 1);
    assert_eq!(calls.load(Ordering::Relaxed), 0);
}

#[test]
fn existing_folder_spelling_is_reused() {
    let t = world();
    fs::create_dir(t.src.join("images")).unwrap();
    old_file(&t.src.join("a.jpg"), b"a");
    let r = req(&t, &t.src, "by-type", FolderLanguage::En);
    let (p, _) = plan(&r);
    assert_eq!(moves(&t, &p), [mv("a.jpg", "images/a.jpg")]);
    assert!(creates(&t, &p).is_empty());
}

#[test]
fn file_blocking_a_folder_is_reported() {
    let t = world();
    old_file(&t.src.join("Images"), b"i");
    old_file(&t.src.join("a.jpg"), b"a");
    let r = req(&t, &t.src, "by-type", FolderLanguage::En);
    let (p, report) = plan(&r);
    assert!(skips(&t, &report).contains(&("a.jpg".to_owned(), SkipReason::TargetDirBlocked)));
    assert_eq!(moves(&t, &p), [mv("Images", "Other/Images")]);
    assert_eq!(creates(&t, &p), ["Other"]);
}

#[test]
fn identical_file_at_destination_stays() {
    let t = world();
    old_file(&t.src.join("Images/a.jpg"), b"same");
    old_file(&t.src.join("a.jpg"), b"same");
    let r = req(&t, &t.src, "by-type", FolderLanguage::En);
    let (p, report) = plan(&r);
    assert!(p.actions.is_empty(), "{:?}", p.actions);
    assert!(skips(&t, &report).contains(&("a.jpg".to_owned(), SkipReason::DuplicateAtDestination)));
}

#[test]
fn identical_to_a_suffixed_sibling_stays() {
    let t = world();
    old_file(&t.src.join("Images/a.jpg"), b"X1");
    old_file(&t.src.join("Images/a (1).jpg"), b"Y2");
    old_file(&t.src.join("a.jpg"), b"Y2");
    let r = req(&t, &t.src, "by-type", FolderLanguage::En);
    let (p, report) = plan(&r);
    assert!(p.actions.is_empty(), "{:?}", p.actions);
    assert!(skips(&t, &report).contains(&("a.jpg".to_owned(), SkipReason::DuplicateAtDestination)));
}

#[test]
fn different_content_gets_first_free_suffix() {
    let t = world();
    old_file(&t.src.join("Images/a.jpg"), b"one");
    old_file(&t.src.join("Images/a (1).jpg"), b"two");
    old_file(&t.src.join("a.jpg"), b"three");
    let r = req(&t, &t.src, "by-type", FolderLanguage::En);
    let (p, report) = plan(&r);
    assert_eq!(moves(&t, &p), [mv("a.jpg", "Images/a (2).jpg")]);
    assert_eq!(report.renamed.len(), 1);
    assert_eq!(rel(&t, &report.renamed[0].to), "Images/a (2).jpg");
}

#[test]
fn two_sources_same_name_get_suffix_in_sorted_order() {
    for (x, y) in [
        (&b"AAAA"[..], &b"BBBBBB"[..]),
        (&b"BBBBBB"[..], &b"AAAA"[..]),
    ] {
        let t = world();
        old_file(&t.src.join("x/r.pdf"), x);
        old_file(&t.src.join("y/r.pdf"), y);
        let mut r = req(&t, &t.src, "by-type", FolderLanguage::En);
        r.recursive = true;
        let (p, report) = plan(&r);
        assert_eq!(
            moves(&t, &p),
            [
                mv("x/r.pdf", "Documents/r.pdf"),
                mv("y/r.pdf", "Documents/r (1).pdf")
            ]
        );
        assert_eq!(report.renamed.len(), 1);
    }
}

#[test]
fn identical_sources_dedupe_in_plan() {
    let t = world();
    old_file(&t.src.join("x/r.pdf"), b"same");
    old_file(&t.src.join("y/r.pdf"), b"same");
    let mut r = req(&t, &t.src, "by-type", FolderLanguage::En);
    r.recursive = true;
    let (p, report) = plan(&r);
    assert_eq!(moves(&t, &p), [mv("x/r.pdf", "Documents/r.pdf")]);
    assert!(skips(&t, &report).contains(&("y/r.pdf".to_owned(), SkipReason::DuplicateInSource)));
}

#[test]
fn case_only_collision_gets_suffix() {
    let t = world();
    old_file(&t.src.join("Documents/Report.pdf"), b"A");
    old_file(&t.src.join("report.pdf"), b"BB");
    let r = req(&t, &t.src, "by-type", FolderLanguage::En);
    let (p, _) = plan(&r);
    assert_eq!(
        moves(&t, &p),
        [mv("report.pdf", "Documents/report (1).pdf")]
    );
}

#[test]
fn no_rule_and_extension_counts() {
    let t = world();
    for name in ["a.txt", "b.txt", "c"] {
        old_file(&t.src.join(name), b"x");
    }
    let r = req(&t, &t.src, "photos", FolderLanguage::En);
    let (p, report) = plan(&r);
    assert!(p.actions.is_empty());
    assert_eq!(
        skips(&t, &report),
        [
            ("a.txt".to_owned(), SkipReason::NoRule),
            ("b.txt".to_owned(), SkipReason::NoRule),
            ("c".to_owned(), SkipReason::NoRule)
        ]
    );
    assert_eq!(
        report.no_rule_extensions,
        BTreeMap::from([("txt".to_owned(), 2), (String::new(), 1)])
    );
}

#[test]
fn fallback_path_is_special() {
    let t = world();
    old_file(&t.src.join("a.txt"), b"x");
    let mut r = req(&t, &t.src, "photos", FolderLanguage::En);
    r.template = parse_template(
        "name = \"f\"\n[[rules]]\nmatch = { category = \"image\" }\npath = \"pics\"\n[fallback]\npath = \"misc\"\n",
    )
    .unwrap()
    .0;
    let (p, report) = plan(&r);
    assert_eq!(moves(&t, &p), [mv("a.txt", "misc/a.txt")]);
    assert!(report.folders[0].special);
}

#[test]
fn missing_dest_errors() {
    let t = world();
    let r = req(&t, &t.base.join("nope"), "by-type", FolderLanguage::En);
    assert!(matches!(
        organize_plan_with(&r, &RealFs, SystemTime::now(), &fixed),
        Err(OrganizeError::DestNotFound(_))
    ));
    old_file(&t.base.join("file"), b"x");
    let r = req(&t, &t.base.join("file"), "by-type", FolderLanguage::En);
    assert!(matches!(
        organize_plan_with(&r, &RealFs, SystemTime::now(), &fixed),
        Err(OrganizeError::DestNotFound(_))
    ));
    let mut r = req(&t, &t.src, "by-type", FolderLanguage::En);
    r.source = t.base.join("missing");
    assert!(matches!(
        organize_plan_with(&r, &RealFs, SystemTime::now(), &fixed),
        Err(OrganizeError::SourceNotFound(_))
    ));
    r.source = t.base.join("file");
    assert!(matches!(
        organize_plan_with(&r, &RealFs, SystemTime::now(), &fixed),
        Err(OrganizeError::SourceNotADirectory(_))
    ));
}

#[test]
fn project_root_is_refused() {
    let t = world();
    old_file(&t.src.join("package.json"), b"{}");
    let r = req(&t, &t.src, "by-type", FolderLanguage::En);
    assert!(matches!(
        organize_plan_with(&r, &RealFs, SystemTime::now(), &fixed),
        Err(OrganizeError::RootIsProject { marker }) if marker == "package.json"
    ));
}

#[test]
fn folder_inside_a_project_is_refused() {
    let t = world();
    old_file(&t.src.join("Cargo.toml"), b"");
    old_file(&t.src.join("src/deep/main.rs"), b"fn main() {}");
    let mut r = req(&t, &t.src, "by-type", FolderLanguage::En);
    r.source = t.src.join("src/deep");
    assert!(matches!(
        organize_plan_with(&r, &RealFs, SystemTime::now(), &fixed),
        Err(OrganizeError::InsideProject { project, marker })
            if project == t.src && marker == "Cargo.toml"
    ));
}

#[test]
fn inside_of_an_app_bundle_is_refused() {
    let t = world();
    let inside = t.src.join("Pictures.photoslibrary/originals");
    old_file(&inside.join("a.jpg"), b"x");
    let mut r = req(&t, &t.src, "by-type", FolderLanguage::En);
    r.source = inside.clone();
    r.dest = inside;
    assert!(matches!(
        organize_plan_with(&r, &RealFs, SystemTime::now(), &fixed),
        Err(OrganizeError::InsideProject { marker, .. }) if marker == "Pictures.photoslibrary"
    ));
}

/// Dotfiles are often a repository in home: its folders stay usable.
#[test]
fn a_repository_in_home_does_not_block_its_folders() {
    let t = world();
    let home = t.base.join("home");
    fs::create_dir_all(home.join(".git")).unwrap();
    let downloads = home.join("Downloads");
    old_file(&downloads.join("a.jpg"), b"x");
    let mut r = req(&t, &downloads, "by-type", FolderLanguage::En);
    r.source = downloads;
    let (plan, _) = organize_plan_with(&r, &RealFs, SystemTime::now(), &fixed).unwrap();
    assert_eq!(plan.summary().moves, 1);
}

#[test]
fn invalid_exclude_is_reported() {
    let t = world();
    let mut r = req(&t, &t.src, "by-type", FolderLanguage::En);
    r.exclude = vec!["[a".to_owned()];
    assert!(matches!(
        organize_plan_with(&r, &RealFs, SystemTime::now(), &fixed),
        Err(OrganizeError::InvalidExclude { glob, .. }) if glob == "[a"
    ));
}

#[test]
fn no_date_is_a_skip() {
    let t = world();
    old_file(&t.src.join("a.jpg"), b"a");
    let r = req(&t, &t.src, "by-date", FolderLanguage::En);
    let none = |_: &ScannedFile, _: Category| None;
    let (p, report) = organize_plan_with(&r, &RealFs, SystemTime::now(), &none).unwrap();
    assert!(p.actions.is_empty());
    assert_eq!(
        skips(&t, &report),
        [("a.jpg".to_owned(), SkipReason::NoDate)]
    );
}

#[test]
fn date_sources_are_counted() {
    let t = world();
    old_file(&t.src.join("a.jpg"), b"a");
    old_file(&t.src.join("b.jpg"), b"b");
    let r = req(&t, &t.src, "by-date", FolderLanguage::En);
    let (p, report) = plan(&r);
    assert_eq!(
        moves(&t, &p),
        [
            mv("a.jpg", "2024/03-March/a.jpg"),
            mv("b.jpg", "2024/03-March/b.jpg")
        ]
    );
    assert_eq!(creates(&t, &p), ["2024", "2024/03-March"]);
    assert_eq!(
        report.date_sources,
        BTreeMap::from([(DateSource::Modified, 2)])
    );
}

#[test]
fn long_name_needing_suffix_is_too_long() {
    let t = world();
    let name = format!("{}.pdf", "x".repeat(249));
    assert_eq!(name.len(), 253);
    old_file(&t.src.join("Documents").join(&name), b"A");
    old_file(&t.src.join(&name), b"BB");
    let r = req(&t, &t.src, "by-type", FolderLanguage::En);
    let (p, report) = plan(&r);
    assert!(p.actions.is_empty(), "{:?}", p.actions);
    assert!(skips(&t, &report).contains(&(name, SkipReason::PathTooLong)));
}

#[cfg(unix)]
#[test]
fn symlink_candidate_is_never_hashed() {
    let t = world();
    let fifo = t.base.join("fifo");
    let made = std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .is_ok_and(|s| s.success());
    if !made {
        return;
    }
    fs::create_dir(t.src.join("Images")).unwrap();
    std::os::unix::fs::symlink(&fifo, t.src.join("Images/a.jpg")).unwrap();
    old_file(&t.src.join("a.jpg"), b"a");
    let r = req(&t, &t.src, "by-type", FolderLanguage::En);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let result = plan(&r);
        let _ = tx.send(result);
    });
    let (p, _) = rx
        .recv_timeout(Duration::from_secs(10))
        .expect("planner hung");
    assert_eq!(moves(&t, &p), [mv("a.jpg", "Images/a (1).jpg")]);
}

#[cfg(unix)]
#[test]
fn symlinked_folder_level_blocks() {
    let t = world();
    let outside = t.base.join("outside");
    fs::create_dir(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, t.src.join("Images")).unwrap();
    old_file(&t.src.join("a.jpg"), b"a");
    let r = req(&t, &t.src, "by-type", FolderLanguage::En);
    let (p, report) = plan(&r);
    assert!(moves(&t, &p).is_empty());
    assert!(skips(&t, &report).contains(&("a.jpg".to_owned(), SkipReason::TargetDirBlocked)));
}

#[test]
fn duplicate_of_a_later_sibling_is_found() {
    let t = world();
    old_file(&t.src.join("Images/a.jpg"), b"X1");
    old_file(&t.src.join("Images/a (2).jpg"), b"Y2");
    old_file(&t.src.join("a.jpg"), b"Y2");
    let r = req(&t, &t.src, "by-type", FolderLanguage::En);
    let (p, report) = plan(&r);
    assert!(p.actions.is_empty(), "{:?}", p.actions);
    assert!(skips(&t, &report).contains(&("a.jpg".to_owned(), SkipReason::DuplicateAtDestination)));
}

#[cfg(target_os = "linux")]
#[test]
fn stem_placeholder_with_non_utf8_name_is_skipped() {
    use std::os::unix::ffi::OsStrExt;
    let t = world();
    let name = std::ffi::OsStr::from_bytes(b"\xff.txt");
    old_file(&t.src.join(name), b"x");
    let mut r = req(&t, &t.src, "by-type", FolderLanguage::En);
    r.template = parse_template("name = \"s\"\n[[rules]]\nmatch = {}\npath = \"{stem}\"\n")
        .unwrap()
        .0;
    let (p, report) = plan(&r);
    assert!(p.actions.is_empty());
    assert_eq!(report.skipped.len(), 1);
    assert_eq!(report.skipped[0].reason, SkipReason::InvalidName);
}

#[test]
fn plan_passes_m1_validation() {
    let t = world();
    old_file(&t.src.join("a.jpg"), b"a");
    old_file(&t.src.join("b.pdf"), b"b");
    let r = req(&t, &t.src, "by-type", FolderLanguage::En);
    let (p, _) = plan(&r);
    let journal = Journal::open_in_memory().unwrap();
    validate(&p, &protected(&t.base), &journal, &RealFs).unwrap();
}

#[test]
fn dest_elsewhere_and_spanish_names() {
    let t = world();
    let out = t.base.join("out");
    fs::create_dir(&out).unwrap();
    old_file(&t.src.join("a.jpg"), b"a");
    let r = req(&t, &out, "by-type", FolderLanguage::Es);
    let (p, _) = plan(&r);
    match &p.actions[1] {
        Action::Move { to, .. } => assert_eq!(to, &out.join("Imágenes/a.jpg")),
        other => panic!("{other:?}"),
    }
}

// ---- M2b: captures, name dates, rule counts, leftovers, unsafe targets ----

fn req_text(t: &T, dest: &Path, text: &str) -> OrganizeRequest {
    let mut r = req(t, dest, "by-type", FolderLanguage::En);
    r.template = parse_template(text).unwrap().0;
    r.template_label = "custom".to_owned();
    r
}

const INVOICES: &str = r#"
name = "inv"
[[rules]]
match = { name = "Invoice_{supplier}_{year:d4}-{month:d2}", extensions = ["pdf"] }
path  = "Invoices/{supplier}/{year}"
"#;

const EVENTS: &str = r#"
name = "ev"
[[rules]]
match = { name = "{year:d4}-{month:d2}-{day:d2} {event}", category = "image" }
path  = "{year}/{event}"
"#;

#[test]
fn capture_builds_folder() {
    let t = world();
    old_file(&t.src.join("Invoice_Acme_2024-03.pdf"), b"x");
    let r = req_text(&t, &t.src, INVOICES);
    let calls = AtomicUsize::new(0);
    let dates = |_: &ScannedFile, _: Category| {
        calls.fetch_add(1, Ordering::SeqCst);
        Some((date(2020, 1, 1), DateSource::Modified))
    };
    let (p, report) = organize_plan_with(&r, &RealFs, SystemTime::now(), &dates).unwrap();
    assert_eq!(
        moves(&t, &p),
        [mv(
            "Invoice_Acme_2024-03.pdf",
            "Invoices/Acme/2024/Invoice_Acme_2024-03.pdf"
        )]
    );
    assert_eq!(report.date_sources, BTreeMap::from([(DateSource::Name, 1)]));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(report.rule_counts, [1]);
}

#[test]
fn case_variants_of_capture_share_folder() {
    let t = world();
    old_file(&t.src.join("Invoice_ACME_2024-01.pdf"), b"1");
    old_file(&t.src.join("Invoice_Acme_2024-02.pdf"), b"2");
    let (p, _) = plan(&req_text(&t, &t.src, INVOICES));
    assert_eq!(
        creates(&t, &p),
        ["Invoices", "Invoices/ACME", "Invoices/ACME/2024"]
    );
    let targets: Vec<String> = moves(&t, &p).into_iter().map(|(_, to)| to).collect();
    assert_eq!(
        targets,
        [
            "Invoices/ACME/2024/Invoice_ACME_2024-01.pdf",
            "Invoices/ACME/2024/Invoice_Acme_2024-02.pdf"
        ]
    );
}

#[test]
fn nfd_name_captures_nfc_value() {
    let t = world();
    old_file(&t.src.join("2023-05-12 Cafe\u{301}.jpg"), b"x");
    let (p, _) = plan(&req_text(&t, &t.src, EVENTS));
    let created = creates(&t, &p);
    assert_eq!(created, ["2023", "2023/Caf\u{e9}"]);
    assert!(created[1].as_bytes().ends_with("Caf\u{e9}".as_bytes()));
}

#[test]
fn name_date_already_placed_is_exact() {
    let t = world();
    old_file(&t.src.join("2023/Wedding/2024-05-12 Wedding.jpg"), b"x");
    old_file(&t.src.join("2024/Wedding/2024-05-13 Wedding.jpg"), b"y");
    let mut r = req_text(&t, &t.src, EVENTS);
    r.recursive = true;
    let (p, report) = plan(&r);
    assert_eq!(
        moves(&t, &p),
        [mv(
            "2023/Wedding/2024-05-12 Wedding.jpg",
            "2024/Wedding/2024-05-12 Wedding.jpg"
        )]
    );
    assert_eq!(report.already_placed, 1);
}

#[test]
fn invalid_name_date_falls_through() {
    let t = world();
    old_file(&t.src.join("2023-02-30 x.jpg"), b"x");
    let text = format!("{EVENTS}\n[[rules]]\nmatch = {{}}\npath = \"{{category}}\"\n");
    let (p, report) = plan(&req_text(&t, &t.src, &text));
    assert_eq!(
        moves(&t, &p),
        [mv("2023-02-30 x.jpg", "Images/2023-02-30 x.jpg")]
    );
    assert_eq!(report.rule_counts, [0, 1]);
}

#[test]
fn year_above_next_year_falls_through() {
    let t = world();
    old_file(&t.src.join("2999-01-01 x.jpg"), b"x");
    let text = format!("{EVENTS}\n[[rules]]\nmatch = {{}}\npath = \"{{category}}\"\n");
    let (_, report) = plan(&req_text(&t, &t.src, &text));
    assert_eq!(report.rule_counts, [0, 1]);
}

#[test]
fn captured_dot_segment_is_unsafe() {
    let t = world();
    old_file(&t.src.join("Invoice_.git_2024-01.pdf"), b"x");
    let (p, report) = plan(&req_text(&t, &t.src, INVOICES));
    assert!(creates(&t, &p).is_empty());
    assert_eq!(
        skips(&t, &report),
        [(
            "Invoice_.git_2024-01.pdf".to_owned(),
            SkipReason::UnsafeTarget
        )]
    );
}

#[test]
fn captured_marker_name_is_unsafe() {
    let t = world();
    let suppliers = [
        "Makefile",
        "Makefile.",
        "Makefile ",
        "a.sln",
        "X.app.",
        "cargo.TOML",
        ".dirust-tmp-1",
    ];
    for s in suppliers {
        old_file(
            &t.src.join(format!("Invoice_{s}_2024-01.pdf")),
            s.as_bytes(),
        );
    }
    let (p, report) = plan(&req_text(&t, &t.src, INVOICES));
    assert!(moves(&t, &p).is_empty(), "{:?}", moves(&t, &p));
    assert_eq!(report.skipped.len(), suppliers.len());
    assert!(
        report
            .skipped
            .iter()
            .all(|s| s.reason == SkipReason::UnsafeTarget)
    );
}

#[test]
fn stem_segment_is_checked() {
    let t = world();
    old_file(&t.src.join("package.json.bak"), b"x");
    old_file(&t.src.join("notes.bak"), b"y");
    let text = "name = \"x\"\n[[rules]]\nmatch = {}\npath = \"Docs/{stem}\"\n";
    let (p, report) = plan(&req_text(&t, &t.src, text));
    assert_eq!(moves(&t, &p), [mv("notes.bak", "Docs/notes/notes.bak")]);
    assert_eq!(
        skips(&t, &report),
        [("package.json.bak".to_owned(), SkipReason::UnsafeTarget)]
    );
}

#[test]
fn dest_equal_home_is_not_unsafe() {
    let t = world();
    let home = t.base.join("home");
    fs::create_dir(&home).unwrap();
    old_file(&home.join("a.jpg"), b"x");
    fs::create_dir(home.join("Images")).unwrap();
    let mut r = req(&t, &home, "by-type", FolderLanguage::En);
    r.source = home;
    let (p, _) = plan(&r);
    let n = p
        .actions
        .iter()
        .filter(|a| matches!(a, Action::Move { .. }))
        .count();
    assert_eq!(n, 1);
}

#[test]
fn existing_project_at_dest_is_unsafe() {
    let t = world();
    let dest = t.base.join("dest");
    fs::create_dir_all(dest.join("Images/.git")).unwrap();
    old_file(&t.src.join("a.jpg"), b"x");
    let (p, report) = plan(&req(&t, &dest, "by-type", FolderLanguage::En));
    assert!(moves(&t, &p).is_empty());
    assert_eq!(
        skips(&t, &report),
        [("a.jpg".to_owned(), SkipReason::UnsafeTarget)]
    );
}

#[test]
fn existing_bundle_or_protected_level_is_unsafe() {
    let t = world();
    let dest = t.base.join("dest");
    fs::create_dir_all(dest.join("Images.app")).unwrap();
    old_file(&t.src.join("a.jpg"), b"x");
    let text = "name = \"x\"\n[[rules]]\nmatch = {}\npath = \"Images.app/x\"\n";
    let (_, report) = plan(&req_text(&t, &dest, text));
    assert_eq!(
        skips(&t, &report),
        [("a.jpg".to_owned(), SkipReason::UnsafeTarget)]
    );
    // dest/data is dirust's data dir in `protected()`: its subtree is off limits.
    let mut r = req_text(
        &t,
        &t.base,
        "name = \"x\"\n[[rules]]\nmatch = {}\npath = \"data/x\"\n",
    );
    fs::create_dir_all(t.base.join("data")).unwrap();
    r.source = t.src.clone();
    let (_, report) = plan(&r);
    assert_eq!(
        skips(&t, &report),
        [("a.jpg".to_owned(), SkipReason::UnsafeTarget)]
    );
}

#[test]
fn set_value_with_leading_dot_still_allowed() {
    let t = world();
    old_file(&t.src.join("a.jpg"), b"x");
    let text = "name = \"x\"\n[vars.event]\n[[rules]]\nmatch = {}\npath = \"{event}\"\n";
    let mut r = req_text(&t, &t.src, text);
    r.vars.insert("event".to_owned(), ".hidden".to_owned());
    let (p, _) = plan(&r);
    assert_eq!(moves(&t, &p), [mv("a.jpg", ".hidden/a.jpg")]);
}

#[test]
fn leftovers_list_no_rule_and_no_date() {
    let t = world();
    old_file(&t.src.join("b.txt"), b"12");
    old_file(&t.src.join("a.jpg"), b"x");
    let (_, report) = plan(&req(&t, &t.src, "photos", FolderLanguage::En));
    let left: Vec<(String, SkipReason, Category, u64)> = report
        .leftovers
        .iter()
        .map(|l| (rel(&t, &l.path), l.reason, l.category, l.size))
        .collect();
    assert_eq!(
        left,
        [(
            "b.txt".to_owned(),
            SkipReason::NoRule,
            Category::Document,
            2
        )]
    );

    let none = |_: &ScannedFile, _: Category| None;
    let r = req(&t, &t.src, "by-date", FolderLanguage::En);
    let (_, report) = organize_plan_with(&r, &RealFs, SystemTime::now(), &none).unwrap();
    let left: Vec<(String, SkipReason)> = report
        .leftovers
        .iter()
        .map(|l| (rel(&t, &l.path), l.reason))
        .collect();
    assert_eq!(
        left,
        [
            ("a.jpg".to_owned(), SkipReason::NoDate),
            ("b.txt".to_owned(), SkipReason::NoDate)
        ]
    );
}

// ---- M2b: hand placements ----

fn pinned_req(t: &T, template: &str, file: &Path) -> OrganizeRequest {
    let mut r = req(t, &t.src, template, FolderLanguage::En);
    let mut pins = dirust_core::pins::Pins::default();
    pins.insert(file.to_path_buf(), RealFs.entry(file).unwrap().1);
    r.pins = pins;
    r
}

#[test]
fn hand_placed_file_is_skipped() {
    let t = world();
    let file = t.src.join("Memories/a.jpg");
    old_file(&file, b"x");
    let mut r = pinned_req(&t, "by-type", &file);
    r.recursive = true;
    let (p, report) = plan(&r);
    assert!(moves(&t, &p).is_empty());
    assert_eq!(
        skips(&t, &report),
        [("Memories/a.jpg".to_owned(), SkipReason::HandPlaced)]
    );
    assert!(report.rule_counts.iter().all(|&c| c == 0));
}

#[test]
fn changed_stamp_is_not_hand_placed() {
    let t = world();
    let file = t.src.join("Memories/a.jpg");
    old_file(&file, b"x");
    let mut r = pinned_req(&t, "by-type", &file);
    r.recursive = true;
    fs::write(&file, b"edited").unwrap();
    common::touch_old(&file);
    let (p, _) = plan(&r);
    assert_eq!(moves(&t, &p), [mv("Memories/a.jpg", "Images/a.jpg")]);
}

#[test]
fn include_hand_placed_moves_it() {
    let t = world();
    let file = t.src.join("Memories/a.jpg");
    old_file(&file, b"x");
    let mut r = pinned_req(&t, "by-type", &file);
    r.recursive = true;
    r.include_hand_placed = true;
    let (p, _) = plan(&r);
    assert_eq!(moves(&t, &p), [mv("Memories/a.jpg", "Images/a.jpg")]);
}

#[test]
fn assignment_overrides_pin() {
    let t = world();
    let file = t.src.join("Memories/a.jpg");
    old_file(&file, b"x");
    let mut r = pinned_req(&t, "by-type", &file);
    r.recursive = true;
    let json = r#"{"version": 1, "assign": {"Memories/a.jpg": "Trips"}}"#;
    let (a, issues) = dirust_core::organize::assign::Assignments::parse(json.as_bytes()).unwrap();
    r.assignments = Some(a);
    r.assignment_issues = issues;
    let (p, _) = plan(&r);
    assert_eq!(moves(&t, &p), [mv("Memories/a.jpg", "Trips/a.jpg")]);
}

#[test]
fn hand_placed_is_not_a_leftover() {
    let t = world();
    let file = t.src.join("a.txt");
    old_file(&file, b"x");
    let (_, report) = plan(&pinned_req(&t, "photos", &file));
    assert!(report.leftovers.is_empty());
    assert_eq!(
        skips(&t, &report),
        [("a.txt".to_owned(), SkipReason::HandPlaced)]
    );
}

/// The ` (n)` of a name clash can break the whole pattern; the file still
/// belongs where it was put.
#[test]
fn suffixed_file_in_place_stays_even_if_the_pattern_no_longer_matches() {
    let t = world();
    old_file(
        &t.src
            .join("Invoices/Acme/2024/Invoice_Acme_2024-03 (1).pdf"),
        b"x",
    );
    let mut r = req_text(&t, &t.src, INVOICES);
    r.recursive = true;
    let (plan, report) = organize_plan_with(
        &r,
        &RealFs,
        SystemTime::now(),
        &|_: &ScannedFile, _: Category| None,
    )
    .unwrap();
    assert!(plan.actions.is_empty(), "{plan:?}");
    assert_eq!(report.already_placed, 1);
    assert_eq!(report.rule_counts, [1]);
    assert!(report.leftovers.is_empty());
}

/// `(2019)` is part of the name, not a clash suffix.
#[test]
fn a_year_in_parentheses_is_not_a_clash_suffix() {
    let t = world();
    old_file(&t.src.join("Trip/Trip (2019).jpg"), b"x");
    let mut r = req_text(
        &t,
        &t.src,
        "name = \"e\"\n[[rules]]\nmatch = { name = \"{event}\" }\npath = \"{event}\"\n",
    );
    r.recursive = true;
    let (plan, _) = organize_plan_with(
        &r,
        &RealFs,
        SystemTime::now(),
        &|_: &ScannedFile, _: Category| None,
    )
    .unwrap();
    assert_eq!(plan.summary().moves, 1, "{plan:?}");
}

/// A broad rule after the specific one also matches the suffixed name; the
/// file still stays with its unsuffixed twin.
#[test]
fn suffixed_file_in_place_is_not_taken_by_a_later_rule() {
    let t = world();
    old_file(&t.src.join("Camera/IMG_0001.jpg"), b"a");
    old_file(&t.src.join("Camera/IMG_0001 (1).jpg"), b"b");
    let mut r = req_text(
        &t,
        &t.src,
        "name = \"c\"\n[[rules]]\nmatch = { name = \"IMG_{n0:d4}\" }\npath = \"Camera\"\n[[rules]]\nmatch = { category = \"image\" }\npath = \"Images\"\n",
    );
    r.recursive = true;
    let (plan, report) = organize_plan_with(
        &r,
        &RealFs,
        SystemTime::now(),
        &|_: &ScannedFile, _: Category| None,
    )
    .unwrap();
    assert!(plan.actions.is_empty(), "{plan:?}");
    assert_eq!(report.rule_counts, [2, 0]);
}

#[test]
fn suffixed_file_in_its_stem_folder_stays() {
    let t = world();
    old_file(&t.src.join("X/trip/trip (1).jpg"), b"a");
    let mut r = req_text(
        &t,
        &t.src,
        "name = \"c\"\n[[rules]]\nmatch = { name = \"{e:a}\" }\npath = \"X/{stem}\"\n",
    );
    r.recursive = true;
    let (_, report) = organize_plan_with(
        &r,
        &RealFs,
        SystemTime::now(),
        &|_: &ScannedFile, _: Category| None,
    )
    .unwrap();
    assert_eq!(report.already_placed, 1);
    assert!(report.leftovers.is_empty());
}
