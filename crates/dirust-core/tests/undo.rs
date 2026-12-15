#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::fs;

use common::{World, exists, snapshot};
use dirust_core::execute::validate::ValidationError;
use dirust_core::execute::{ActionOutcome, ApplyError, SkipReason};
use dirust_core::fsops::RealFs;
use dirust_core::journal::OperationStatus;
use dirust_core::plan::OperationKind;
use dirust_core::undo::{UndoError, build_undo_plan};

#[test]
fn undo_restores_original_tree_exactly() {
    let w = World::new();
    let before = snapshot(&w.root);
    let mut s = w.session(&RealFs);
    let organized = w.run(&mut s, &w.plan()).unwrap();
    assert_ne!(snapshot(&w.root), before);

    let undo = build_undo_plan(s.journal(), None).unwrap();
    assert_eq!(undo.kind, OperationKind::Undo);
    assert_eq!(undo.undo_of, Some(organized.operation.0));
    assert_eq!(undo.roots, vec![w.sorted.clone()]);
    assert_eq!(undo.dest, Some(w.root.clone()));
    let report = w.run(&mut s, &undo).unwrap();
    assert_eq!(report.status, OperationStatus::Completed);
    assert_eq!(snapshot(&w.root), before);
    assert!(!exists(&w.sorted));
    let original = s.journal().operation(organized.operation).unwrap().unwrap();
    assert_eq!(original.undone_by, Some(report.operation));
}

#[test]
fn undo_skips_occupied_original_path() {
    let w = World::new();
    let mut s = w.session(&RealFs);
    let organized = w.run(&mut s, &w.plan()).unwrap();
    fs::write(w.root.join("a.txt"), b"new file").unwrap();
    let report = w.undo_latest(&mut s).unwrap();
    assert_eq!(report.status, OperationStatus::Partial);
    assert!(report.outcomes.iter().any(|o| matches!(
        o,
        ActionOutcome::Skipped {
            reason: SkipReason::DestinationExists,
            ..
        }
    )));
    assert_eq!(fs::read(w.root.join("a.txt")).unwrap(), b"new file");
    assert_eq!(fs::read(w.sorted.join("a.txt")).unwrap(), b"alpha");
    assert!(
        s.journal()
            .operation(organized.operation)
            .unwrap()
            .unwrap()
            .undone_by
            .is_none()
    );
}

#[test]
fn undo_skips_modified_file() {
    let w = World::new();
    let mut s = w.session(&RealFs);
    w.run(&mut s, &w.plan()).unwrap();
    fs::write(w.sorted.join("a.txt"), b"alpha edited later").unwrap();
    let report = w.undo_latest(&mut s).unwrap();
    assert!(report.outcomes.iter().any(|o| matches!(
        o,
        ActionOutcome::Skipped {
            reason: SkipReason::SourceChanged,
            ..
        }
    )));
    assert_eq!(
        fs::read(w.sorted.join("a.txt")).unwrap(),
        b"alpha edited later"
    );
    assert!(!exists(&w.root.join("a.txt")));
}

#[test]
fn partial_undo_can_be_finished_later() {
    let w = World::new();
    let before = snapshot(&w.root);
    let mut s = w.session(&RealFs);
    let organized = w.run(&mut s, &w.plan()).unwrap();
    let blocker = w.root.join("a.txt");
    fs::write(&blocker, b"blocker").unwrap();
    let first = w.undo_latest(&mut s).unwrap();
    assert_eq!(first.status, OperationStatus::Partial);

    fs::remove_file(&blocker).unwrap();
    let second_plan = build_undo_plan(s.journal(), None).unwrap();
    assert_eq!(second_plan.undo_of, Some(organized.operation.0));
    assert_eq!(
        second_plan.actions.len(),
        2,
        "only a.txt and the dir remain: {second_plan:?}"
    );
    let second = w.run(&mut s, &second_plan).unwrap();
    assert_eq!(second.status, OperationStatus::Completed);
    assert_eq!(snapshot(&w.root), before);
    let original = s.journal().operation(organized.operation).unwrap().unwrap();
    assert_eq!(original.undone_by, Some(second.operation));
}

#[test]
fn same_undo_plan_cannot_be_applied_twice() {
    let w = World::new();
    let mut s = w.session(&RealFs);
    w.run(&mut s, &w.plan()).unwrap();
    let undo = build_undo_plan(s.journal(), None).unwrap();
    w.run(&mut s, &undo).unwrap();
    let err = w.run(&mut s, &undo).unwrap_err();
    assert!(
        matches!(err, ApplyError::Invalid(ValidationError::AlreadyUndone)),
        "{err:?}"
    );
}

#[test]
fn nothing_to_undo_on_empty_journal() {
    let w = World::new();
    let s = w.session(&RealFs);
    assert!(matches!(
        build_undo_plan(s.journal(), None),
        Err(UndoError::NothingToUndo)
    ));
}

#[test]
fn already_undone_is_reported() {
    let w = World::new();
    let mut s = w.session(&RealFs);
    let organized = w.run(&mut s, &w.plan()).unwrap();
    w.undo_latest(&mut s).unwrap();
    assert!(matches!(
        build_undo_plan(s.journal(), Some(organized.operation)),
        Err(UndoError::AlreadyUndone(_))
    ));
    assert!(matches!(
        build_undo_plan(s.journal(), None),
        Err(UndoError::NothingToUndo)
    ));
}

#[test]
fn undo_of_an_undo_is_refused() {
    let w = World::new();
    let mut s = w.session(&RealFs);
    w.run(&mut s, &w.plan()).unwrap();
    let undone = w.undo_latest(&mut s).unwrap();
    assert!(matches!(
        build_undo_plan(s.journal(), Some(undone.operation)),
        Err(UndoError::IsUndo(_))
    ));
}

#[test]
fn unknown_operation_is_not_found() {
    let w = World::new();
    let s = w.session(&RealFs);
    let missing = dirust_core::journal::OperationId(42);
    assert!(matches!(
        build_undo_plan(s.journal(), Some(missing)),
        Err(UndoError::NotFound(_))
    ));
}
