#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Adversarial tests for assignments and captured targets (M2b spec §6.3, §8,
//! §13.2, §13.4), at the planner level.

mod common;

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime};

use common::old_file;
use dirust_core::classify::Category;
use dirust_core::execute::validate::validate;
use dirust_core::fsops::{FileSystem, RealFs};
use dirust_core::journal::Journal;
use dirust_core::names::FolderLanguage;
use dirust_core::organize::assign::Assignments;
use dirust_core::organize::date::DateSource;
use dirust_core::organize::report::{PlanReport, SkipReason};
use dirust_core::organize::scan::ScannedFile;
use dirust_core::organize::{OrganizeError, OrganizeRequest, organize_plan_with};
use dirust_core::paths::{AppDirs, ProtectedPaths};
use dirust_core::plan::{Action, Plan};
use dirust_core::template::parse_template;
use jiff::civil::{Date, date};
use serde_json::json;

const NOTHING: &str = "name = \"t\"\n[[rules]]\nmatch = { glob = \"zzz-never\" }\npath = \"Z\"\n";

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

fn req(t: &T, template: &str, entries: &[(&str, &str)]) -> OrganizeRequest {
    let (assignments, assignment_issues) = if entries.is_empty() {
        (None, Vec::new())
    } else {
        let map: BTreeMap<&str, &str> = entries.iter().copied().collect();
        let text = json!({ "version": 1, "assign": map }).to_string();
        let (a, i) = Assignments::parse(text.as_bytes()).unwrap();
        (Some(a), i)
    };
    OrganizeRequest {
        source: t.src.clone(),
        dest: t.src.clone(),
        template: parse_template(template).unwrap().0,
        template_label: "t".to_owned(),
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
        assignments,
        assignment_issues,
        pins: Default::default(),
        include_hand_placed: false,
    }
}

fn fixed(_: &ScannedFile, _: Category) -> Option<(Date, DateSource)> {
    Some((date(2024, 3, 5), DateSource::Modified))
}

fn run(r: &OrganizeRequest) -> Result<(Plan, PlanReport), OrganizeError> {
    let out = organize_plan_with(r, &RealFs, SystemTime::now(), &fixed)?;
    // A plan the planner builds must pass the validator that guards apply.
    let journal = Journal::open_in_memory().unwrap();
    validate(&out.0, &r.protected, &journal, &RealFs).unwrap();
    Ok(out)
}

fn codes(r: &OrganizeRequest) -> Vec<&'static str> {
    match run(r) {
        Err(OrganizeError::InvalidAssignments(i)) => i.into_iter().map(|i| i.code).collect(),
        other => panic!("expected invalid assignments, got {other:?}"),
    }
}

/// (from, to) relative to `from_base` and `to_base`, `/`-joined.
fn moves(p: &Plan, from_base: &Path, to_base: &Path) -> Vec<(String, String)> {
    let rel = |p: &Path, base: &Path| {
        p.strip_prefix(base)
            .unwrap()
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/")
    };
    p.actions
        .iter()
        .filter_map(|a| match a {
            Action::Move { from, to, .. } => Some((rel(from, from_base), rel(to, to_base))),
            _ => None,
        })
        .collect()
}

/// Perform the plan with plain std calls.
fn perform(p: &Plan) {
    for a in &p.actions {
        match a {
            Action::CreateDir { path } => fs::create_dir(path).unwrap(),
            Action::Move { from, to, .. } => {
                assert!(!to.exists(), "would overwrite {}", to.display());
                fs::rename(from, to).unwrap();
            }
            Action::RemoveEmptyDir { path } => fs::remove_dir(path).unwrap(),
            _ => {}
        }
    }
}

// ------------------------------------------------------------- keys

#[cfg(target_os = "linux")]
mod normalization {
    use super::*;

    const NFC: &str = "caf\u{e9}.jpg";
    const NFD: &str = "cafe\u{301}.jpg";

    /// §8.2: a key that names a skipped file byte for byte leaves that file
    /// where it is; §3 anti-goal: never move a file nobody named.
    #[test]
    fn key_of_an_in_use_file_moves_its_normalization_twin() {
        let t = world();
        old_file(&t.src.join(NFC), b"the other file");
        old_file(&t.src.join(NFD), b"named, but being downloaded");
        old_file(&t.src.join(format!("{NFD}.part")), b"");
        // The sibling `.part` marks only the NFD name as in use.
        let (p, report) = run(&req(&t, NOTHING, &[(NFD, "Work")])).unwrap();
        assert_eq!(moves(&p, &t.src, &t.src), [], "nobody named the NFC file");
        let skipped = report.assigned.unwrap().skipped;
        assert_eq!(skipped.len(), 1);
        assert_eq!(skipped[0].reason, SkipReason::InUse);
    }

    /// Same, for a file the scan never listed (`exclude`).
    #[test]
    fn key_of_an_excluded_file_moves_its_normalization_twin() {
        let t = world();
        old_file(&t.src.join(NFC), b"the other file");
        old_file(&t.src.join(NFD), b"excluded");
        let mut r = req(&t, NOTHING, &[(NFD, "Work")]);
        r.exclude = vec![NFD.to_owned()];
        let (p, _) = run(&r).unwrap();
        assert_eq!(moves(&p, &t.src, &t.src), [], "nobody named the NFC file");
    }

    /// §8.2: a key naming a file the scan skipped is not an error. An agent
    /// that retypes an NFD name writes NFC, which works for scanned files.
    #[test]
    fn nfc_key_of_an_in_use_nfd_file_is_an_error() {
        let t = world();
        old_file(&t.src.join(NFD), b"x");
        old_file(&t.src.join(format!("{NFD}.part")), b"");
        let result = run(&req(&t, NOTHING, &[(NFC, "Work")]));
        let (_, report) = result.expect("a skipped file is reported, not an error");
        assert_eq!(
            report.assigned.unwrap().skipped[0].reason,
            SkipReason::InUse
        );
    }

    /// §8.2 first row, §13.4: with both spellings present, each exact key
    /// takes its own file.
    #[test]
    fn exact_key_takes_the_wrong_twin() {
        for (key, other) in [(NFC, NFD), (NFD, NFC)] {
            let t = world();
            old_file(&t.src.join(NFC), b"composed");
            old_file(&t.src.join(NFD), b"decomposed");
            let (p, report) = run(&req(&t, NOTHING, &[(key, "Work")])).unwrap();
            assert_eq!(
                moves(&p, &t.src, &t.src),
                [(key.to_owned(), format!("Work/{key}"))]
            );
            let left: Vec<&Path> = report.leftovers.iter().map(|l| l.path.as_path()).collect();
            assert_eq!(left, [t.src.join(other).as_path()]);
        }
    }
}

// ----------------------------------------------------------- values

/// §8.1: `~`, `.` and `..` are never folder names. Sanitization trims
/// trailing dots and spaces, so it must not bring them back.
#[test]
fn sanitizing_brings_back_a_tilde_folder() {
    for value in ["~ ", "~.", "a/~ /b", "~. ."] {
        let t = world();
        old_file(&t.src.join("n.txt"), b"n");
        match run(&req(&t, NOTHING, &[("n.txt", value)])) {
            Err(OrganizeError::InvalidAssignments(_)) => {}
            Err(e) => panic!("{e}"),
            Ok((p, _)) => {
                for (_, to) in moves(&p, &t.src, &t.src) {
                    assert!(
                        !to.split('/').any(|s| s == "~"),
                        "{value:?} plans a folder named `~`: {to}"
                    );
                }
            }
        }
    }
}

/// §8.1, §8.3, §13.4: whatever the value, a file lands strictly inside the
/// destination and never in a hidden, temp, project or bundle folder.
#[test]
fn hostile_value_escapes_or_creates_a_bad_folder() {
    let values = [
        "..",
        "../x",
        "a/../..",
        "/etc",
        "C:x",
        "C:/x",
        "c:",
        "\\\\srv\\share",
        "a\\b",
        "~",
        "~/x",
        "./a",
        "a//b",
        "a/",
        ".git",
        ".GIT",
        "a/.hidden",
        "\u{1}.git",
        ".git ",
        "Makefile",
        "makefile.",
        "PACKAGE.JSON",
        "x.sln",
        "X.SLN ",
        "My.app",
        "My.APP.",
        ".dirust-tmp-1-1",
        "CON",
        "nul.txt",
        "a/b:c",
        " ",
        "...",
        "\u{202e}gnp",
    ];
    for value in values {
        let t = world();
        old_file(&t.src.join("n.txt"), b"n");
        let Ok((p, _)) = run(&req(&t, NOTHING, &[("n.txt", value)])) else {
            continue;
        };
        for a in &p.actions {
            let Action::Move { to, .. } = a else { continue };
            let rel = to.strip_prefix(&t.src).expect("inside dest");
            let folder = rel.parent().unwrap();
            assert!(folder.components().count() > 0, "{value:?} is not the root");
            for c in folder.components() {
                assert!(matches!(c, Component::Normal(_)), "{value:?}: {rel:?}");
                let s = c.as_os_str().to_str().unwrap().to_lowercase();
                assert!(
                    !s.starts_with('.')
                        && !s.ends_with(['.', ' '])
                        && !s.ends_with(".app")
                        && !s.ends_with(".sln")
                        && !["makefile", "package.json", "con", "nul.txt"].contains(&s.as_str()),
                    "{value:?}: {rel:?}"
                );
            }
        }
    }
}

/// §8.3: with `--dest` elsewhere, projects, bundles, protected folders and
/// files at the destination are refused, and nothing is planned.
#[test]
fn separate_dest_accepts_an_unsafe_location() {
    let t = world();
    let dest = t.base.join("dest");
    for d in ["Proj/src", "Old.app/in", "Plain", "cfg-parent"] {
        fs::create_dir_all(dest.join(d)).unwrap();
    }
    fs::write(dest.join("Proj/Cargo.toml"), "").unwrap();
    fs::write(dest.join("afile"), "").unwrap();
    for name in ["1.txt", "2.txt", "3.txt", "4.txt", "5.txt"] {
        old_file(&t.src.join(name), name.as_bytes());
    }
    let mut r = req(
        &t,
        NOTHING,
        &[
            ("1.txt", "Proj"),
            ("2.txt", "proj/src/new"),
            ("3.txt", "Plain/ok"),
            ("4.txt", "afile"),
            ("5.txt", "afile/sub"),
        ],
    );
    r.dest = dest;
    assert_eq!(codes(&r), ["invalid_target"; 4]);
}

/// §8.3: a protected folder below the destination is refused.
#[test]
fn assignment_reaches_a_protected_folder() {
    let t = world();
    fs::create_dir_all(t.base.join("cfg/templates")).unwrap();
    old_file(&t.src.join("a.txt"), b"a");
    let mut r = req(&t, NOTHING, &[("a.txt", "cfg/templates")]);
    r.dest = t.base;
    assert_eq!(codes(&r), ["invalid_target"]);
}

// ---------------------------------------------- combining with rules

/// §8.4: collisions between assigned and rule-placed files get suffixes,
/// duplicates stay, and no target is used twice.
#[test]
fn assigned_and_rule_placed_files_overwrite_each_other() {
    const BY_CATEGORY: &str =
        "name = \"t\"\n[[rules]]\nmatch = { category = \"image\" }\npath = \"Pics\"\n";
    let t = world();
    old_file(&t.src.join("a/x.jpg"), b"one");
    old_file(&t.src.join("b/X.JPG"), b"two");
    old_file(&t.src.join("c/x.jpg"), b"one");
    old_file(&t.src.join("d/x (1).jpg"), b"four");
    old_file(&t.src.join("Pics/x.jpg"), b"already there");
    let mut r = req(
        &t,
        BY_CATEGORY,
        &[("b/X.JPG", "PICS"), ("d/x (1).jpg", "pics")],
    );
    r.recursive = true;
    let (p, report) = run(&r).unwrap();
    let m = moves(&p, &t.src, &t.src);
    assert_eq!(m.len(), 3, "{m:?}");
    let targets: HashSet<String> = m.iter().map(|(_, to)| to.to_lowercase()).collect();
    assert_eq!(targets.len(), 3, "{m:?}");
    assert!(
        m.iter().all(|(_, to)| to.starts_with("Pics/")),
        "one folder: {m:?}"
    );
    assert!(!targets.contains("pics/x.jpg"));
    assert!(
        report
            .skipped
            .iter()
            .any(|s| s.reason == SkipReason::DuplicateInSource)
    );
    perform(&p);
}

/// §8.4, §13.2: case and normalization variants of an assigned folder, a
/// captured folder and each other share one new folder.
#[test]
fn folder_variants_split_into_several_folders() {
    const T: &str = "name = \"t\"\n[[rules]]\nmatch = { name = \"inv_{who}\" }\npath = \"{who}\"\n";
    let t = world();
    old_file(&t.src.join("a.txt"), b"a");
    old_file(&t.src.join("b.txt"), b"b");
    old_file(&t.src.join("inv_CAF\u{c9}.pdf"), b"c");
    let (p, _) = run(&req(
        &t,
        T,
        &[("a.txt", "Caf\u{e9}"), ("b.txt", "cafe\u{301}")],
    ))
    .unwrap();
    let m = moves(&p, &t.src, &t.src);
    assert_eq!(m.len(), 3);
    assert!(
        m.iter().all(|(_, to)| to.starts_with("Caf\u{e9}/")),
        "{m:?}"
    );
}

/// §8.4: a file may not be assigned to a folder with its own name, and that
/// must not lose it.
#[test]
fn file_assigned_to_a_folder_named_like_itself() {
    let t = world();
    old_file(&t.src.join("Contracts"), b"a file without extension");
    old_file(&t.src.join("b.txt"), b"b");
    let r = req(
        &t,
        NOTHING,
        &[("Contracts", "Contracts"), ("b.txt", "contracts/2024")],
    );
    assert_eq!(codes(&r), ["invalid_target"; 2]);
}

/// §8.4: a new folder and a file planned under the same name must not clash.
#[test]
fn planned_file_and_assigned_folder_share_a_name() {
    let t = world();
    old_file(&t.src.join("in/Taxes"), b"file called Taxes");
    old_file(&t.src.join("z.txt"), b"z");
    let mut r = req(&t, NOTHING, &[("in/Taxes", ""), ("z.txt", "taxes")]);
    r.recursive = true;
    match run(&r) {
        Err(OrganizeError::InvalidAssignments(_)) => {}
        Err(e) => panic!("{e}"),
        Ok((p, _)) => perform(&p),
    }
}

// --------------------------------------------------------- captures

/// §13.2: a captured value never changes the depth of the target, never
/// leaves the destination and never makes an unsafe folder.
#[test]
fn captured_value_injects_a_path() {
    const T: &str =
        "name = \"t\"\n[[rules]]\nmatch = { name = \"inv_{who}_end\" }\npath = \"Out/{who}/In\"\n";
    let t = world();
    let long = "w".repeat(230);
    let mut names = vec![
        "..", ".git", "...", ". .", "CON", "com1.x", "~", "x.", "x ", "Makefile", "a.app", "p.SLN",
        "-", &long,
    ];
    if cfg!(unix) {
        names.extend([
            "..\\..\\x",
            "C:\\x",
            "\u{7}bell",
            "a\nb",
            ".dirust-tmp-1-2",
            "<|>",
        ]);
    }
    for (i, who) in names.iter().enumerate() {
        old_file(
            &t.src.join(format!("inv_{who}_end.pdf")),
            format!("{i}").as_bytes(),
        );
    }
    let (p, report) = run(&req(&t, T, &[])).unwrap();
    let m = moves(&p, &t.src, &t.src);
    let unsafe_targets = report
        .skipped
        .iter()
        .filter(|s| s.reason == SkipReason::UnsafeTarget)
        .count();
    assert_eq!(m.len() + unsafe_targets, names.len(), "{m:?}");
    for (from, to) in &m {
        let parts: Vec<&str> = to.split('/').collect();
        assert_eq!(parts.len(), 4, "{from} -> {to}");
        assert_eq!((parts[0], parts[2]), ("Out", "In"));
        let who = parts[1];
        assert!(
            !who.starts_with('.') && !who.ends_with(['.', ' ']) && !who.contains(['\\', '\n', ':']),
            "{from} -> {to}"
        );
    }
    perform(&p);
}

/// §6.3, §13.3: an impossible day falls through to the next rule, and the
/// file's own date is used there.
#[test]
fn impossible_day_does_not_fall_through() {
    const T: &str = r#"
name = "t"
[[rules]]
match = { name = "{year:d4}-{month:d2}-{day:d2} {event}" }
path = "Events/{year}/{event}"
[[rules]]
path = "Rest/{year}"
"#;
    let t = world();
    for n in [
        "2023-02-29 Trip.jpg",
        "2020-02-29 Trip.jpg",
        "1899-01-01 Trip.jpg",
    ] {
        old_file(&t.src.join(n), n.as_bytes());
    }
    let (p, report) = run(&req(&t, T, &[])).unwrap();
    let mut m: Vec<String> = moves(&p, &t.src, &t.src)
        .into_iter()
        .map(|(_, to)| to)
        .collect();
    m.sort();
    assert_eq!(
        m,
        [
            "Events/2020/Trip/2020-02-29 Trip.jpg",
            "Rest/2024/1899-01-01 Trip.jpg",
            "Rest/2024/2023-02-29 Trip.jpg",
        ]
    );
    assert_eq!(report.rule_counts, [1, 2]);
    assert_eq!(report.date_sources.get(&DateSource::Name), Some(&1));
}

/// Plan Review Focus 1 (a second run plans 0 moves): the ` (n)` dirust itself
/// adds on a name clash must not become part of a captured value.
#[test]
fn collision_suffix_leaks_into_the_capture_on_the_next_run() {
    const T: &str = "name = \"t\"\n[[rules]]\nmatch = { name = \"Invoice_{supplier}\" }\npath = \"Invoices/{supplier}\"\n";
    let t = world();
    old_file(&t.src.join("a/Invoice_Acme.pdf"), b"january");
    old_file(&t.src.join("b/Invoice_Acme.pdf"), b"february");
    let mut r = req(&t, T, &[]);
    r.recursive = true;
    let (p, report) = run(&r).unwrap();
    assert_eq!(report.renamed.len(), 1);
    perform(&p);
    let (p, _) = run(&r).unwrap();
    assert_eq!(
        moves(&p, &t.src, &t.src),
        [],
        "the second run splits files it had already placed"
    );
}
