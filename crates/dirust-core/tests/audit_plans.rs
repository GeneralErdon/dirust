#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Auditor: hand-crafted hostile plans (JSON tricks, undo plans that lie,
//! overlapping roots/destinations, chains and cycles).

use std::fs;
use std::path::Path;

mod common;

use common::{World, exists, snapshot};
use dirust_core::execute::validate::validate;
use dirust_core::execute::{ActionOutcome, ApplyError, ApplyReport};
use dirust_core::fsops::{FileSystem, RealFs};
use dirust_core::journal::{Journal, OperationId, OperationStatus};
use dirust_core::plan::{Action, OperationKind, PLAN_FORMAT_VERSION, Plan};
use dirust_core::progress::{CancelToken, Event, NoProgress, ProgressSink};
use dirust_core::session::Session;
use dirust_core::undo::build_undo_plan;

fn run(w: &World, s: &mut Session, plan: &Plan) -> Result<ApplyReport, ApplyError> {
    w.run_with(&RealFs, s, plan, &NoProgress, &CancelToken::default())
}

fn plan_of(w: &World, actions: Vec<Action>) -> Plan {
    Plan {
        format_version: PLAN_FORMAT_VERSION,
        kind: OperationKind::Organize,
        roots: vec![w.root.clone()],
        dest: Some(w.sorted.clone()),
        undo_of: None,
        actions,
    }
}

fn mv(from: &Path, to: &Path) -> Action {
    Action::Move {
        from: from.to_path_buf(),
        to: to.to_path_buf(),
        stamp: RealFs.entry(from).unwrap().1,
        pinned: false,
    }
}

fn json_str(p: &Path) -> String {
    serde_json::to_string(&p.to_str().unwrap()).unwrap()
}

// ------------------------------------------------------------ JSON tricks

#[test]
fn duplicate_keys_are_rejected_not_silently_resolved() {
    let w = World::new();
    let root = json_str(&w.root);
    let dest = json_str(&w.sorted);
    let a = json_str(&w.root.join("a.txt"));
    let etc = json_str(Path::new("/etc/passwd"));
    let cases = [
        format!(
            r#"{{"format_version":1,"format_version":1,"kind":"organize","roots":[{root}],"dest":{dest},"undo_of":null,"actions":[]}}"#
        ),
        format!(
            r#"{{"format_version":1,"kind":"organize","roots":[{root}],"dest":{dest},"dest":"/etc","undo_of":null,"actions":[]}}"#
        ),
        format!(
            r#"{{"format_version":1,"kind":"organize","kind":"undo","roots":[{root}],"dest":{dest},"undo_of":null,"actions":[]}}"#
        ),
        format!(
            r#"{{"format_version":1,"kind":"organize","roots":[{root}],"dest":{dest},"undo_of":null,"actions":[{{"op":"create_dir","op":"remove_empty_dir","path":{dest}}}]}}"#
        ),
        format!(
            r#"{{"format_version":1,"kind":"organize","roots":[{root}],"dest":{dest},"undo_of":null,"actions":[{{"op":"create_dir","path":{dest},"path":{etc}}}]}}"#
        ),
        format!(
            r#"{{"format_version":1,"kind":"organize","roots":[{root}],"dest":{dest},"undo_of":null,"actions":[{{"op":"move","from":{a},"to":{dest},"to":{etc},"stamp":{{"size":5,"mtime_ns":0}}}}]}}"#
        ),
        format!(
            r#"{{"format_version":1,"kind":"organize","roots":[{root}],"dest":{dest},"undo_of":null,"actions":[{{"op":"move","from":{a},"to":{dest},"stamp":{{"size":5,"size":6,"mtime_ns":0}}}}]}}"#
        ),
    ];
    for (i, json) in cases.iter().enumerate() {
        let parsed = Plan::from_json(json);
        assert!(
            parsed.is_err(),
            "case {i}: duplicate key accepted as {parsed:?}"
        );
    }
}

#[test]
fn odd_numbers_are_clean_errors() {
    let w = World::new();
    let root = json_str(&w.root);
    let a = json_str(&w.root.join("a.txt"));
    let to = json_str(&w.sorted.join("a.txt"));
    let template = |version: &str, size: &str, mtime: &str, undo_of: &str| {
        format!(
            r#"{{"format_version":{version},"kind":"organize","roots":[{root}],"dest":{root},"undo_of":{undo_of},"actions":[{{"op":"move","from":{a},"to":{to},"stamp":{{"size":{size},"mtime_ns":{mtime}}}}}]}}"#
        )
    };
    let bad = [
        template("4294967297", "1", "0", "null"),
        template("-1", "1", "0", "null"),
        template("1.0", "1", "0", "null"),
        template("\"1\"", "1", "0", "null"),
        template("1e0", "1", "0", "null"),
        template("1", "-1", "0", "null"),
        template("1", "18446744073709551616", "0", "null"),
        template("1", "1e30", "0", "null"),
        template("1", "1", "9223372036854775808", "null"),
        template("1", "1", "-9223372036854775809", "null"),
        template("1", "1", "0", "1.5"),
        template("1", "1", "0", "9223372036854775808"),
        template("1", "1", "0", "\"1\""),
        template("1", "1", "NaN", "null"),
    ];
    for (i, json) in bad.iter().enumerate() {
        assert!(Plan::from_json(json).is_err(), "case {i} accepted: {json}");
    }
    // Extremes that do parse must not panic anywhere downstream.
    let extreme = template("1", "18446744073709551615", "-9223372036854775808", "null");
    let plan = Plan::from_json(&extreme).unwrap();
    assert_eq!(plan.summary().bytes_moved, u64::MAX);
    let mut s = w.session(&RealFs);
    assert!(matches!(
        run(&w, &mut s, &plan),
        Err(ApplyError::StalePlan { .. })
    ));
}

/// Path objects are as strict as the rest of the plan (`deny_unknown_fields`).
#[cfg(unix)]
#[test]
fn path_objects_with_extra_or_conflicting_keys_are_rejected() {
    let w = World::new();
    let root = json_str(&w.root);
    let cases = [
        r#"{"unix_bytes":"2f746d70","evil":"/etc"}"#,
        r#"{"unix_bytes":"2f746d70","windows_wide":"2f00"}"#,
    ];
    for (i, path) in cases.iter().enumerate() {
        let json = format!(
            r#"{{"format_version":1,"kind":"organize","roots":[{root}],"dest":{path},"undo_of":null,"actions":[]}}"#
        );
        let parsed = Plan::from_json(&json);
        assert!(
            parsed.is_err(),
            "case {i}: ambiguous path object accepted: {parsed:?}"
        );
    }
}

#[test]
fn extreme_undo_of_values_change_nothing() {
    let w = World::new();
    let mut s = w.session(&RealFs);
    let op = run(&w, &mut s, &w.plan()).unwrap().operation;
    let undo = build_undo_plan(s.journal(), Some(op)).unwrap();
    for bogus in [i64::MAX, i64::MIN, -1, 0] {
        let plan = Plan {
            undo_of: Some(bogus),
            ..undo.clone()
        };
        let err = run(&w, &mut s, &plan).unwrap_err();
        assert!(
            matches!(err, ApplyError::Invalid(ref v) if v.reason() == "undo_target_missing"),
            "undo_of {bogus}: {err:?}"
        );
    }
    assert_eq!(s.journal().list_operations(100).unwrap().len(), 1);
    assert!(exists(&w.sorted.join("a.txt")));
}

// ------------------------------------------------------------ undo_of on an organize plan

/// An organize plan claiming to be the undo of an operation is malformed for its
/// kind: it must be rejected by validation, never journaled as such.
#[test]
fn organize_plan_with_undo_of_an_existing_op_is_not_journaled_as_an_undo() {
    let w = World::new();
    let mut s = w.session(&RealFs);
    let first = run(
        &w,
        &mut s,
        &plan_of(
            &w,
            vec![Action::CreateDir {
                path: w.sorted.clone(),
            }],
        ),
    )
    .unwrap()
    .operation;
    let mut plan = plan_of(&w, vec![mv(&w.root.join("a.txt"), &w.sorted.join("a.txt"))]);
    plan.undo_of = Some(first.0);
    match run(&w, &mut s, &plan) {
        Err(ApplyError::Invalid(_)) => assert!(exists(&w.root.join("a.txt"))),
        Ok(report) => {
            let rec = s.journal().operation(report.operation).unwrap().unwrap();
            assert_eq!(
                rec.undo_of, None,
                "an organize operation was journaled as an undo of {first:?}: {rec:?}"
            );
        }
        Err(e) => panic!("{e:?}"),
    }
}

/// Same, with a target that does not exist: today the foreign key fails inside
/// `begin_operation` and the plan problem surfaces as a *journal* error.
#[test]
fn organize_plan_with_unknown_undo_of_is_a_validation_error_not_a_journal_error() {
    let w = World::new();
    let mut s = w.session(&RealFs);
    let mut plan = w.plan();
    plan.undo_of = Some(4242);
    let result = run(&w, &mut s, &plan);
    assert!(
        matches!(result, Err(ApplyError::Invalid(_))),
        "expected a validation error, got {result:?}"
    );
    assert!(exists(&w.root.join("a.txt")));
}

// ------------------------------------------------------------ undo plans that lie

struct Undoable {
    w: World,
    s: Session,
    op: OperationId,
    undo: Plan,
}

fn undoable() -> Undoable {
    let w = World::new();
    let mut s = w.session(&RealFs);
    let op = run(&w, &mut s, &w.plan()).unwrap().operation;
    let undo = build_undo_plan(s.journal(), Some(op)).unwrap();
    assert_eq!(undo.actions.len(), 3);
    Undoable { w, s, op, undo }
}

fn assert_not_an_inverse(u: &mut Undoable, plan: &Plan, what: &str) {
    let err = run(&u.w, &mut u.s, plan).unwrap_err();
    assert!(
        matches!(err, ApplyError::Invalid(ref v) if v.reason() == "not_an_inverse"),
        "{what}: {err:?}"
    );
    assert!(exists(&u.w.sorted.join("a.txt")) && exists(&u.w.sorted.join("b.jpg")));
}

#[test]
fn undo_plan_reordered_is_rejected() {
    let mut u = undoable();
    let mut plan = u.undo.clone();
    plan.actions.swap(0, 1);
    assert_not_an_inverse(&mut u, &plan, "reordered");
}

#[test]
fn undo_plan_with_altered_stamp_is_rejected() {
    let mut u = undoable();
    let mut plan = u.undo.clone();
    if let Action::Move { stamp, .. } = &mut plan.actions[0] {
        stamp.mtime_ns += 1;
    }
    assert_not_an_inverse(&mut u, &plan, "altered stamp");
}

#[test]
fn undo_plan_with_duplicated_action_is_rejected() {
    let mut u = undoable();
    let mut plan = u.undo.clone();
    plan.actions.insert(1, plan.actions[0].clone());
    assert_not_an_inverse(&mut u, &plan, "duplicated");
}

#[test]
fn undo_plan_with_redirected_target_is_rejected() {
    let mut u = undoable();
    let mut plan = u.undo.clone();
    if let Action::Move { to, .. } = &mut plan.actions[0] {
        *to = u.w.root.join("renamed-on-the-way.txt");
    }
    assert_not_an_inverse(&mut u, &plan, "redirected");
}

#[test]
fn undo_plan_pointing_at_another_operation_is_rejected() {
    let mut u = undoable();
    // A second, unrelated operation.
    fs::write(u.w.root.join("c.txt"), b"charlie").unwrap();
    let other = run(
        &u.w,
        &mut u.s,
        &plan_of(
            &u.w,
            vec![mv(&u.w.root.join("c.txt"), &u.w.sorted.join("c.txt"))],
        ),
    )
    .unwrap()
    .operation;
    let plan = Plan {
        undo_of: Some(other.0),
        ..u.undo.clone()
    };
    assert_not_an_inverse(&mut u, &plan, "undo_of points elsewhere");
}

#[test]
fn undo_plan_smuggling_an_extra_action_is_rejected() {
    let mut u = undoable();
    let mut plan = u.undo.clone();
    plan.actions.push(Action::CreateDir {
        path: u.w.root.join("smuggled"),
    });
    assert_not_an_inverse(&mut u, &plan, "extra action");
    assert!(!exists(&u.w.root.join("smuggled")));
}

#[test]
fn undo_plan_with_hostile_roots_changes_nothing_but_what_the_journal_allows() {
    let mut u = undoable();
    let plan = Plan {
        roots: vec![std::path::PathBuf::from(if cfg!(windows) {
            "C:\\"
        } else {
            "/"
        })],
        ..u.undo.clone()
    };
    let err = run(&u.w, &mut u.s, &plan).unwrap_err();
    assert!(matches!(err, ApplyError::Invalid(_)), "{err:?}");
}

/// An empty undo plan is a "subset" of the expected inverse. It must at least
/// not mark the target undone nor change anything.
#[test]
fn empty_undo_plan_never_marks_the_target_undone() {
    let mut u = undoable();
    let plan = Plan {
        actions: vec![],
        ..u.undo.clone()
    };
    let _ = run(&u.w, &mut u.s, &plan);
    let rec = u.s.journal().operation(u.op).unwrap().unwrap();
    assert_eq!(rec.undone_by, None);
    assert!(exists(&u.w.sorted.join("a.txt")));
    // The real undo still works afterwards.
    let undo = build_undo_plan(u.s.journal(), None).unwrap();
    assert_eq!(
        run(&u.w, &mut u.s, &undo).unwrap().status,
        OperationStatus::Completed
    );
}

// ------------------------------------------------------------ overlapping root / dest

#[test]
fn dest_equal_to_root_with_overlapping_paths_never_loses_a_file() {
    let w = World::new();
    fs::create_dir(w.root.join("sub")).unwrap();
    fs::write(w.root.join("sub/f"), b"f").unwrap();
    let before = snapshot(&w.root);
    let plan = Plan {
        dest: Some(w.root.clone()),
        ..plan_of(
            &w,
            vec![
                // Into a regular file.
                mv(&w.root.join("a.txt"), &w.root.join("b.jpg").join("a.txt")),
                // Onto an existing directory.
                mv(&w.root.join("sub/f"), &w.root.join("sub")),
                // Onto the root itself.
                mv(&w.root.join("b.jpg"), &w.root),
            ],
        )
    };
    let mut s = w.session(&RealFs);
    match run(&w, &mut s, &plan) {
        Err(ApplyError::Invalid(_)) => {}
        Ok(report) => assert!(
            report
                .outcomes
                .iter()
                .all(|o| !matches!(o, ActionOutcome::Done { .. })),
            "{report:?}"
        ),
        Err(e) => panic!("{e:?}"),
    }
    assert_eq!(snapshot(&w.root), before);
}

#[test]
fn removing_the_dest_before_moving_into_it_never_loses_a_file() {
    let w = World::new();
    fs::create_dir(&w.sorted).unwrap();
    let plan = plan_of(
        &w,
        vec![
            Action::RemoveEmptyDir {
                path: w.sorted.clone(),
            },
            mv(&w.root.join("a.txt"), &w.sorted.join("a.txt")),
        ],
    );
    let mut s = w.session(&RealFs);
    let report = run(&w, &mut s, &plan).unwrap();
    assert!(
        matches!(report.outcomes[1], ActionOutcome::Failed { .. }),
        "{report:?}"
    );
    assert_eq!(fs::read(w.root.join("a.txt")).unwrap(), b"alpha");
}

#[test]
fn chains_and_cycles_never_lose_and_undo_cleanly() {
    let w = World::new();
    let (a, b, c) = (w.root.join("a.txt"), w.root.join("b.jpg"), w.root.join("c"));
    let dest_root = |actions| Plan {
        dest: Some(w.root.clone()),
        ..plan_of(&w, actions)
    };
    let before = snapshot(&w.root);
    let mut s = w.session(&RealFs);
    // Cycle: both targets exist, nothing may move.
    let report = run(&w, &mut s, &dest_root(vec![mv(&a, &b), mv(&b, &a)])).unwrap();
    assert_eq!(report.status, OperationStatus::Partial, "{report:?}");
    assert_eq!(snapshot(&w.root), before);
    // Chain in the "wrong" order: first is blocked, second goes.
    let report = run(&w, &mut s, &dest_root(vec![mv(&a, &b), mv(&b, &c)])).unwrap();
    assert_eq!(fs::read(&a).unwrap(), b"alpha");
    assert_eq!(fs::read(&c).unwrap(), b"bravo!");
    let undo = build_undo_plan(s.journal(), Some(report.operation)).unwrap();
    run(&w, &mut s, &undo).unwrap();
    assert_eq!(snapshot(&w.root), before);
    // Chain in the "right" order: both go; undo restores.
    let report = run(&w, &mut s, &dest_root(vec![mv(&b, &c), mv(&a, &b)])).unwrap();
    assert_eq!(report.status, OperationStatus::Completed);
    assert_eq!(fs::read(&b).unwrap(), b"alpha");
    let undo = build_undo_plan(s.journal(), Some(report.operation)).unwrap();
    assert_eq!(
        run(&w, &mut s, &undo).unwrap().status,
        OperationStatus::Completed
    );
    assert_eq!(snapshot(&w.root), before);
}

struct CancelAfterFirst(CancelToken);
impl ProgressSink for CancelAfterFirst {
    fn on_event(&self, event: Event<'_>) {
        if matches!(event, Event::ActionFinished { .. }) {
            self.0.cancel();
        }
    }
}

/// `reversed_actions` matches by path only (ruling T6). When one operation
/// touches the same directory more than once, a partial undo followed by a
/// second undo must still end at the original tree.
#[test]
fn repeated_dir_actions_in_one_operation_undo_back_to_the_original_tree() {
    let w = World::new();
    let x = w.root.join("x");
    let plan = Plan {
        dest: Some(w.root.clone()),
        ..plan_of(
            &w,
            vec![
                Action::CreateDir { path: x.clone() },
                Action::RemoveEmptyDir { path: x.clone() },
                Action::CreateDir { path: x.clone() },
            ],
        )
    };
    let before = snapshot(&w.root);
    let mut s = w.session(&RealFs);
    let validated = validate(&plan, &w.protected, s.journal(), &RealFs);
    if validated.is_err() {
        return; // rejecting such a plan is also fine
    }
    assert_eq!(
        run(&w, &mut s, &plan).unwrap().status,
        OperationStatus::Completed
    );
    let undo = build_undo_plan(s.journal(), None).unwrap();
    let cancel = CancelToken::default();
    let first = w
        .run_with(
            &RealFs,
            &mut s,
            &undo,
            &CancelAfterFirst(cancel.clone()),
            &cancel,
        )
        .unwrap();
    assert_eq!(first.status, OperationStatus::Cancelled);
    if let Ok(rest) = build_undo_plan(s.journal(), None) {
        run(&w, &mut s, &rest).unwrap();
    }
    assert_eq!(
        snapshot(&w.root),
        before,
        "after a cancelled undo and a second undo, {x:?} should be gone again"
    );
}

#[test]
fn validation_is_independent_of_the_journal_for_organize() {
    // Sanity: an in-memory journal sees the same verdicts as a file journal.
    let w = World::new();
    let plan = w.plan();
    let j = Journal::open_in_memory().unwrap();
    validate(&plan, &w.protected, &j, &RealFs).unwrap();
}
