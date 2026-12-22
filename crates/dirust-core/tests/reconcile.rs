#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::PathBuf;

use dirust_core::fsops::{FileSystem, RealFs};
use dirust_core::journal::reconcile::reconcile;
use dirust_core::journal::{ActionStatus, Journal, OperationId, OperationStatus};
use dirust_core::plan::{
    Action, FileStamp, OperationKind, PLAN_FORMAT_VERSION, Plan, temp_name_for,
};

struct Crash {
    _dir: tempfile::TempDir,
    from: PathBuf,
    to: PathBuf,
    journal: Journal,
    op: OperationId,
    stamp: FileStamp,
}

/// Journal a pending move of `src/f` to `dst/f`, as if dirust crashed mid-action.
fn crash_with_pending_move() -> Crash {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    let dst = dir.path().join("dst");
    fs::create_dir(&src).unwrap();
    fs::create_dir(&dst).unwrap();
    let from = src.join("f");
    fs::write(&from, b"content").unwrap();
    let stamp = RealFs.entry(&from).unwrap().1;
    let to = dst.join("f");
    let action = Action::Move {
        from: from.clone(),
        to: to.clone(),
        stamp,
        pinned: false,
    };
    let plan = Plan {
        format_version: PLAN_FORMAT_VERSION,
        kind: OperationKind::Organize,
        roots: vec![src],
        dest: Some(dst),
        undo_of: None,
        actions: vec![action],
    };
    let mut journal = Journal::open(&dir.path().join("journal.db")).unwrap();
    let op = journal.begin_operation(&plan).unwrap();
    journal.record_pending(op, 0, &plan.actions[0]).unwrap();
    Crash {
        _dir: dir,
        from,
        to,
        journal,
        op,
        stamp,
    }
}

fn status_of(c: &Crash) -> (ActionStatus, Option<String>) {
    let row = c.journal.actions(c.op).unwrap().remove(0);
    (row.status, row.reason)
}

#[test]
fn temp_named_file_that_is_not_a_prefix_of_the_source_is_kept() {
    // Final ruling (audit #1): the name alone does not prove we created it.
    let mut c = crash_with_pending_move();
    let squatter = c.to.parent().unwrap().join(temp_name_for(c.op.0, 0));
    fs::write(&squatter, b"user data").unwrap();
    let fixed = reconcile(&mut c.journal, &RealFs).unwrap();
    assert_eq!(fixed[0].resolved_to, ActionStatus::Failed);
    assert_eq!(fs::read(&squatter).unwrap(), b"user data");
    assert!(c.from.exists());
}

#[test]
fn pending_move_completed_on_disk_becomes_done() {
    let mut c = crash_with_pending_move();
    fs::rename(&c.from, &c.to).unwrap();
    let fixed = reconcile(&mut c.journal, &RealFs).unwrap();
    assert_eq!(fixed.len(), 1);
    assert_eq!(fixed[0].resolved_to, ActionStatus::Done);
    let row = c.journal.actions(c.op).unwrap().remove(0);
    assert_eq!(row.status, ActionStatus::Done);
    assert_eq!(row.after, Some(c.stamp));
}

#[test]
fn pending_move_not_started_becomes_failed_and_temp_is_removed() {
    let mut c = crash_with_pending_move();
    let parent = c.to.parent().unwrap().to_path_buf();
    let ours = parent.join(temp_name_for(c.op.0, 0));
    let unrelated = parent.join(".dirust-tmp-9-9");
    // A crashed copy is a prefix of the source ("content").
    fs::write(&ours, b"cont").unwrap();
    fs::write(&unrelated, b"not ours").unwrap();
    let fixed = reconcile(&mut c.journal, &RealFs).unwrap();
    assert_eq!(fixed[0].resolved_to, ActionStatus::Failed);
    assert_eq!(status_of(&c).0, ActionStatus::Failed);
    assert!(!ours.exists());
    assert!(unrelated.exists());
    assert!(c.from.exists());
}

#[test]
fn same_size_different_mtime_is_to_mismatch() {
    let mut c = crash_with_pending_move();
    fs::remove_file(&c.from).unwrap();
    fs::write(&c.to, b"CONTENT").unwrap();
    let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
    fs::File::options()
        .write(true)
        .open(&c.to)
        .unwrap()
        .set_modified(old)
        .unwrap();
    let fixed = reconcile(&mut c.journal, &RealFs).unwrap();
    assert_eq!(fixed[0].resolved_to, ActionStatus::Failed);
    assert_eq!(fixed[0].note, "to_mismatch");
}

#[test]
fn both_missing_is_failed() {
    let mut c = crash_with_pending_move();
    fs::remove_file(&c.from).unwrap();
    let fixed = reconcile(&mut c.journal, &RealFs).unwrap();
    assert_eq!(fixed[0].note, "both_missing");
}

#[cfg(unix)]
#[test]
fn crash_after_hardlink_is_both_present() {
    let mut c = crash_with_pending_move();
    fs::hard_link(&c.from, &c.to).unwrap();
    let fixed = reconcile(&mut c.journal, &RealFs).unwrap();
    assert_eq!(fixed[0].resolved_to, ActionStatus::Failed);
    assert_eq!(fixed[0].note, "both_present");
    assert!(c.from.exists());
}

#[test]
fn crash_mid_cross_device_copy_removes_temp() {
    let mut c = crash_with_pending_move();
    let tmp = c.to.parent().unwrap().join(temp_name_for(c.op.0, 0));
    fs::copy(&c.from, &tmp).unwrap();
    reconcile(&mut c.journal, &RealFs).unwrap();
    assert!(!tmp.exists());
    assert!(c.from.exists());
    assert!(!c.to.exists());
    assert_eq!(status_of(&c).0, ActionStatus::Failed);
}

#[test]
fn pending_create_dir_existing_becomes_done() {
    let dir = tempfile::tempdir().unwrap();
    let made = dir.path().join("made");
    let missing = dir.path().join("missing");
    fs::create_dir(&made).unwrap();
    let plan = Plan {
        format_version: PLAN_FORMAT_VERSION,
        kind: OperationKind::Organize,
        roots: vec![dir.path().to_path_buf()],
        dest: Some(dir.path().to_path_buf()),
        undo_of: None,
        actions: vec![
            Action::CreateDir { path: made },
            Action::CreateDir { path: missing },
        ],
    };
    let mut journal = Journal::open_in_memory().unwrap();
    let op = journal.begin_operation(&plan).unwrap();
    journal.record_pending(op, 0, &plan.actions[0]).unwrap();
    journal.record_pending(op, 1, &plan.actions[1]).unwrap();
    reconcile(&mut journal, &RealFs).unwrap();
    let statuses: Vec<_> = journal
        .actions(op)
        .unwrap()
        .iter()
        .map(|r| r.status)
        .collect();
    assert_eq!(statuses, [ActionStatus::Done, ActionStatus::Failed]);
}

#[test]
fn running_operation_becomes_stopped() {
    let mut c = crash_with_pending_move();
    reconcile(&mut c.journal, &RealFs).unwrap();
    assert_eq!(
        c.journal.operation(c.op).unwrap().unwrap().status,
        OperationStatus::Stopped
    );
    assert!(
        reconcile(&mut c.journal, &RealFs).unwrap().is_empty(),
        "second run finds nothing"
    );
}

#[test]
fn session_open_reconciles() {
    let c = crash_with_pending_move();
    let journal_path = c
        .from
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("journal.db");
    let lock_path = journal_path.with_file_name("apply.lock");
    let Crash {
        journal, op, from, ..
    } = c;
    drop(journal);
    let session =
        dirust_core::session::Session::open_at(&lock_path, &journal_path, &RealFs).unwrap();
    assert_eq!(session.reconciled().len(), 1);
    assert_eq!(
        session.journal().operation(op).unwrap().unwrap().status,
        OperationStatus::Stopped
    );
    assert!(from.exists());
}

#[test]
fn crashed_rename_of_a_verified_copy_is_finished_from_the_temp_file() {
    // Final review (Important 2): if the temp -> to rename was lost but the
    // source removal on the other disk survived, the temp file is the only
    // copy. Reconcile must put it in place, not report the file as missing.
    let mut c = crash_with_pending_move();
    let tmp = c.to.parent().unwrap().join(temp_name_for(c.op.0, 0));
    RealFs.copy_preserving(&c.from, &tmp).unwrap();
    fs::remove_file(&c.from).unwrap();
    let fixed = reconcile(&mut c.journal, &RealFs).unwrap();
    assert_eq!(fixed[0].resolved_to, ActionStatus::Done, "{fixed:?}");
    assert_eq!(fs::read(&c.to).unwrap(), b"content");
    assert!(!tmp.exists());
}

#[test]
fn temp_file_that_does_not_match_the_plan_is_kept_when_both_are_missing() {
    let mut c = crash_with_pending_move();
    let tmp = c.to.parent().unwrap().join(temp_name_for(c.op.0, 0));
    fs::write(&tmp, b"something else entirely").unwrap();
    fs::remove_file(&c.from).unwrap();
    let fixed = reconcile(&mut c.journal, &RealFs).unwrap();
    assert_eq!(fixed[0].resolved_to, ActionStatus::Failed);
    assert_eq!(fs::read(&tmp).unwrap(), b"something else entirely");
    assert!(!c.to.exists());
}
