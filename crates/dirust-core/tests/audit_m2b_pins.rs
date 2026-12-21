#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Adversarial tests for hand placements (M2b spec §9, §13.8) against the
//! real journal, and an end-to-end search for data loss.

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use common::{World, old_file, snapshot};
use dirust_core::classify::Category;
use dirust_core::execute::validate::validate;
use dirust_core::fsops::{FileSystem, RealFs};
use dirust_core::journal::OperationId;
use dirust_core::names::FolderLanguage;
use dirust_core::organize::assign::Assignments;
use dirust_core::organize::date::DateSource;
use dirust_core::organize::report::PlanReport;
use dirust_core::organize::scan::ScannedFile;
use dirust_core::organize::{OrganizeError, OrganizeRequest, organize_plan_with};
use dirust_core::pins::Pins;
use dirust_core::plan::{Action, FileStamp, OperationKind, PLAN_FORMAT_VERSION, Plan};
use dirust_core::session::Session;
use dirust_core::template::parse_template;
use dirust_core::undo::build_undo_plan;
use jiff::civil::{Date, date};
use serde_json::json;

const PICS: &str = "name = \"t\"\n[[rules]]\nmatch = { category = \"image\" }\npath = \"Pics\"\n";

fn stamp(p: &Path) -> FileStamp {
    RealFs.entry(p).unwrap().1
}

fn plan_of(w: &World, actions: Vec<Action>) -> Plan {
    Plan {
        format_version: PLAN_FORMAT_VERSION,
        kind: OperationKind::Organize,
        roots: vec![w.root.clone()],
        dest: Some(w.root.clone()),
        undo_of: None,
        actions,
    }
}

fn pin(path: &Path) -> Action {
    Action::Pin {
        path: path.to_path_buf(),
        stamp: stamp(path),
    }
}

fn mv(from: &Path, to: &Path, pinned: bool) -> Action {
    Action::Move {
        from: from.to_path_buf(),
        to: to.to_path_buf(),
        stamp: stamp(from),
        pinned,
    }
}

fn is_pinned(s: &Session, path: &Path) -> bool {
    let pins = s.journal().pins().unwrap();
    path.exists() && pins.is_hand_placed(path, stamp(path))
}

fn try_organize(
    w: &World,
    template: &str,
    assign: &BTreeMap<String, String>,
    pins: Pins,
) -> Result<(Plan, PlanReport), OrganizeError> {
    let assignments = (!assign.is_empty()).then(|| {
        let text = json!({ "version": 1, "assign": assign }).to_string();
        let (a, issues) = Assignments::parse(text.as_bytes()).unwrap();
        assert_eq!(issues, []);
        a
    });
    let dates = |_: &ScannedFile, _: Category| -> Option<(Date, DateSource)> {
        Some((date(2024, 1, 1), DateSource::Modified))
    };
    organize_plan_with(
        &OrganizeRequest {
            source: w.root.clone(),
            dest: w.root.clone(),
            template: parse_template(template).unwrap().0,
            template_label: "t".to_owned(),
            vars: BTreeMap::new(),
            recursive: true,
            include_hidden: false,
            exclude: vec![],
            min_age: Duration::from_secs(60),
            lang: FolderLanguage::En,
            protected: w.protected.clone(),
            assignments,
            assignment_issues: vec![],
            pins,
            include_hand_placed: false,
        },
        &RealFs,
        SystemTime::now(),
        &dates,
    )
}

fn organize(
    w: &World,
    template: &str,
    assign: &BTreeMap<String, String>,
    pins: Pins,
) -> (Plan, PlanReport) {
    try_organize(w, template, assign, pins).unwrap()
}

// ------------------------------------------------------------- undo

/// §9.1, §16.2: "undo removes the operation's pins", also when the operation
/// only pinned files that were already in place.
#[test]
fn an_operation_with_only_pins_cannot_be_undone() {
    let w = World::new();
    let mut s = w.session(&RealFs);
    let a = w.root.join("a.txt");
    let op = w
        .run(&mut s, &plan_of(&w, vec![pin(&a)]))
        .unwrap()
        .operation;
    assert!(is_pinned(&s, &a));
    let undo = build_undo_plan(s.journal(), Some(op)).expect("the operation was never undone");
    w.run(&mut s, &undo).unwrap();
    assert!(!is_pinned(&s, &a), "undo must release the hand placement");
}

/// M1 undo contract: `undo` without an id reverses the latest undoable
/// operation. A pin-only operation must not stand in the way of older ones.
#[test]
fn a_pin_only_operation_blocks_undo_of_earlier_work() {
    let w = World::new();
    let mut s = w.session(&RealFs);
    let before = snapshot(&w.root);
    w.run(&mut s, &w.plan()).unwrap();
    w.run(&mut s, &plan_of(&w, vec![pin(&w.sorted.join("a.txt"))]))
        .unwrap();
    // At most one undo per operation is needed to get back.
    for _ in 0..2 {
        match build_undo_plan(s.journal(), None) {
            Ok(p) => {
                w.run(&mut s, &p).unwrap();
            }
            Err(e) => panic!("undo is stuck: {e}"),
        }
        if snapshot(&w.root) == before {
            return;
        }
    }
    panic!("the first operation was not undone");
}

/// §9.1: undo deletes *that operation's* pins. A placement made by an
/// earlier operation, not undone, must survive.
#[test]
fn undo_of_a_repeated_assignment_forgets_the_first_one() {
    let w = World::new();
    let mut s = w.session(&RealFs);
    let (a, b) = (w.root.join("a.txt"), w.root.join("b.jpg"));
    fs::create_dir(&w.sorted).unwrap();
    let placed = w.sorted.join("a.txt");
    w.run(&mut s, &plan_of(&w, vec![mv(&a, &placed, true)]))
        .unwrap();
    // The same assignment again, together with another file.
    let second = plan_of(
        &w,
        vec![pin(&placed), mv(&b, &w.sorted.join("b.jpg"), true)],
    );
    w.run(&mut s, &second).unwrap();
    w.undo_latest(&mut s).unwrap();
    assert!(b.exists(), "the second operation was undone");
    assert!(
        is_pinned(&s, &placed),
        "the first operation still stands, so its hand placement must too"
    );
}

/// §9.2: a second override re-pins at the new place, and its undo brings the
/// file back to where the first one put it, still hand-placed.
#[test]
fn undo_of_a_second_override_loses_the_first_pin() {
    let w = World::new();
    let mut s = w.session(&RealFs);
    let (x, y) = (w.root.join("x.txt"), w.root.join("y.txt"));
    w.run(
        &mut s,
        &plan_of(&w, vec![mv(&w.root.join("a.txt"), &x, true)]),
    )
    .unwrap();
    w.run(&mut s, &plan_of(&w, vec![mv(&x, &y, true)])).unwrap();
    assert!(is_pinned(&s, &y));
    w.undo_latest(&mut s).unwrap();
    assert!(is_pinned(&s, &x));
    assert!(!is_pinned(&s, &y));
    // Then undoing the first one releases it.
    w.undo_latest(&mut s).unwrap();
    assert!(w.root.join("a.txt").exists());
    assert_eq!(s.journal().pins().unwrap().len(), 0);
}

// ------------------------------------------------- hand-edited plans

/// §13 / Task 4: `apply` never trusts a plan file, `Pin` and `pinned`
/// included.
#[test]
fn hand_edited_pins_pass_validation() {
    let w = World::new();
    let mut s = w.session(&RealFs);
    let outside = w.base.join("outside.txt");
    fs::write(&outside, b"o").unwrap();
    fs::create_dir_all(w.base.join("cfg")).unwrap();
    let a = w.root.join("a.txt");
    let bad = |path: PathBuf| Action::Pin {
        path,
        stamp: stamp(&a),
    };
    for actions in [
        vec![pin(&outside)],
        vec![bad(w.root.join("../outside.txt"))],
        vec![bad(PathBuf::from("a.txt"))],
        vec![pin(&a), pin(&a)],
        vec![pin(&a), mv(&a, &w.root.join("c.txt"), true)],
        vec![bad(w.root.join("missing.txt"))],
        vec![bad(w.root.clone())],
    ] {
        let text = plan_of(&w, actions).to_json().unwrap();
        let plan = Plan::from_json(&text).unwrap();
        assert!(w.run(&mut s, &plan).is_err(), "accepted: {text}");
    }
    assert_eq!(s.journal().pins().unwrap().len(), 0);
    assert_eq!(s.journal().list_operations(9).unwrap(), []);
}

/// §16 ruling 10: undo never pins, even when the undo plan is edited to.
#[test]
fn edited_undo_plan_pins_a_file() {
    let w = World::new();
    let mut s = w.session(&RealFs);
    w.run(&mut s, &w.plan()).unwrap();
    let mut undo = build_undo_plan(s.journal(), None).unwrap();
    for a in &mut undo.actions {
        if let Action::Move { pinned, .. } = a {
            *pinned = true;
        }
    }
    assert!(validate(&undo, &w.protected, s.journal(), &RealFs).is_err());
}

#[cfg(unix)]
#[test]
fn a_pin_follows_a_symlink() {
    let w = World::new();
    let mut s = w.session(&RealFs);
    let link = w.root.join("link.txt");
    std::os::unix::fs::symlink(w.root.join("a.txt"), &link).unwrap();
    let action = Action::Pin {
        path: link,
        stamp: stamp(&w.root.join("a.txt")),
    };
    assert!(w.run(&mut s, &plan_of(&w, vec![action])).is_err());
}

/// §9.3: pins use the lossless path codec.
#[cfg(target_os = "linux")]
#[test]
fn a_non_utf8_pin_does_not_round_trip() {
    use std::os::unix::ffi::OsStrExt;
    let w = World::new();
    let mut s = w.session(&RealFs);
    let to = w.root.join(std::ffi::OsStr::from_bytes(b"caf\xe9.txt"));
    let plan = plan_of(&w, vec![mv(&w.root.join("a.txt"), &to, true)]);
    let plan = Plan::from_json(&plan.to_json().unwrap()).unwrap();
    w.run(&mut s, &plan).unwrap();
    assert!(is_pinned(&s, &to));
}

// ------------------------------------------------------- end to end

/// §9.2: every hand placement survives the next run, also when it got a
/// ` (n)` suffix; an edited one goes back to the rules; a replaced one is
/// not hand-placed.
#[test]
fn suffixed_or_edited_placements_are_misjudged() {
    let w = World::new();
    let mut s = w.session(&RealFs);
    old_file(&w.root.join("a.txt"), b"alpha");
    old_file(&w.root.join("b.jpg"), b"bravo");
    old_file(&w.root.join("Memories/p.jpg"), b"not mine");
    for i in 0..3 {
        old_file(
            &w.root.join(format!("d{i}/p.jpg")),
            format!("{i}").as_bytes(),
        );
    }
    let assign: BTreeMap<String, String> = (0..3)
        .map(|i| (format!("d{i}/p.jpg"), "memories".to_owned()))
        .collect();
    let (p, report) = organize(&w, PICS, &assign, Pins::default());
    assert_eq!(report.renamed.len(), 3);
    w.run(&mut s, &p).unwrap();
    let placed: Vec<PathBuf> = (1..=3)
        .map(|n| w.root.join(format!("Memories/p ({n}).jpg")))
        .collect();
    assert!(placed.iter().all(|f| is_pinned(&s, f)));

    // Edited: longer content. Replaced: another file at the pinned path.
    old_file(&placed[0], b"edited content");
    fs::rename(&placed[1], w.root.join("elsewhere.jpg")).unwrap();
    old_file(&placed[1], b"another file");
    let (p, _) = organize(&w, PICS, &BTreeMap::new(), s.journal().pins().unwrap());
    let from: Vec<&Path> = p
        .actions
        .iter()
        .filter_map(|a| match a {
            Action::Move { from, .. } => Some(from.as_path()),
            _ => None,
        })
        .collect();
    assert!(from.contains(&placed[0].as_path()), "edited: {from:?}");
    assert!(from.contains(&placed[1].as_path()), "replaced: {from:?}");
    assert!(!from.contains(&placed[2].as_path()), "untouched: {from:?}");
}

/// No data loss of any sort: random trees and assignments, a run, a second
/// plan, then undo. Contents are never lost, the second plan leaves every
/// hand placement alone, and undo restores the tree.
#[test]
fn random_assignments_lose_a_file_or_cannot_be_undone() {
    let mut x = 42u64;
    let mut below = move |n: usize| {
        x = x
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        usize::try_from((x >> 33) % n as u64).unwrap()
    };
    let dirs = ["", "in/", "in/deep/", "Pics/", "Work/A/"];
    let names = ["p.jpg", "P.JPG", "p (1).jpg", "n.txt", "Work", "p"];
    let targets = ["", "Work", "work/a", "Pics", "New/Sub", "in"];
    let mut applied = 0;
    for round in 0..120 {
        let w = World::new();
        fs::remove_file(w.root.join("a.txt")).unwrap();
        fs::remove_file(w.root.join("b.jpg")).unwrap();
        let mut assign = BTreeMap::new();
        for _ in 0..3 + below(8) {
            let rel = format!("{}{}", dirs[below(dirs.len())], names[below(names.len())]);
            let path = w.root.join(&rel);
            // Skip clashes, also on case-insensitive disks.
            if path.symlink_metadata().is_ok()
                || path.ancestors().skip(1).any(|a| a.is_file())
                || (rel == "Work" && w.root.join("Work").exists())
            {
                continue;
            }
            old_file(&path, format!("content {}", below(4)).as_bytes());
            if below(2) == 0 {
                assign.insert(rel, targets[below(targets.len())].to_owned());
            }
        }
        let contents = || {
            let mut v: Vec<Vec<u8>> = snapshot(&w.root).into_iter().filter_map(|e| e.1).collect();
            v.sort();
            v
        };
        let (before, all) = (snapshot(&w.root), contents());
        let mut s = w.session(&RealFs);
        let p = match try_organize(&w, PICS, &assign, Pins::default()) {
            Ok((p, _)) => p,
            // A file in the way of a folder is a legitimate refusal.
            Err(OrganizeError::InvalidAssignments(_)) => continue,
            Err(e) => panic!("round {round}: {e}"),
        };
        if p.actions.is_empty() {
            continue;
        }
        let first = w.run(&mut s, &p).unwrap();
        applied += 1;
        assert_eq!(contents(), all, "round {round}: {p:?}");
        let (again, _) = organize(&w, PICS, &BTreeMap::new(), s.journal().pins().unwrap());
        for a in &again.actions {
            if let Action::Move { from, .. } = a {
                assert!(
                    !is_pinned(&s, from),
                    "round {round}: moves hand-placed {from:?}"
                );
            }
        }
        if p.actions.iter().all(|a| matches!(a, Action::Pin { .. })) {
            continue;
        }
        let undo = build_undo_plan(s.journal(), Some(OperationId(first.operation.0))).unwrap();
        w.run(&mut s, &undo).unwrap();
        assert_eq!(snapshot(&w.root), before, "round {round}");
        assert_eq!(s.journal().pins().unwrap().len(), 0, "round {round}");
    }
    assert!(applied > 40, "{applied}");
}
