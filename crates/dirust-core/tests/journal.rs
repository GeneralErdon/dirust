#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};

use dirust_core::fsops::RealFs;
use dirust_core::journal::lock::{ApplyLock, LockError};
use dirust_core::journal::{ActionStatus, Journal, JournalError, OperationStatus};
use dirust_core::plan::{Action, FileStamp, OperationKind, PLAN_FORMAT_VERSION, Plan};
use dirust_core::session::{Session, SessionError};

fn plan_with(actions: Vec<Action>) -> Plan {
    Plan {
        format_version: PLAN_FORMAT_VERSION,
        kind: OperationKind::Organize,
        roots: vec!["/r".into()],
        dest: Some("/d".into()),
        undo_of: None,
        actions,
    }
}

fn mv(from: &str, to: &str) -> Action {
    Action::Move {
        from: from.into(),
        to: to.into(),
        stamp: FileStamp {
            size: 3,
            mtime_ns: 42,
        },
        pinned: false,
    }
}

fn user_version(path: &Path) -> i64 {
    let conn = rusqlite::Connection::open(path).unwrap();
    conn.query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap()
}

#[test]
fn open_creates_missing_parent_dirs() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a/b/journal.db");
    Journal::open(&path).unwrap();
    assert!(path.exists());
}

#[test]
fn uses_wal_mode() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal.db");
    let _j = Journal::open(&path).unwrap();
    let conn = rusqlite::Connection::open(&path).unwrap();
    let mode: String = conn
        .query_row("PRAGMA journal_mode", [], |r| r.get(0))
        .unwrap();
    assert_eq!(mode, "wal");
}

#[test]
fn operation_and_action_lifecycle() {
    let mut j = Journal::open_in_memory().unwrap();
    let plan = plan_with(vec![mv("/r/a", "/d/a"), mv("/r/b", "/d/b")]);
    let op = j.begin_operation(&plan).unwrap();
    let a0 = j.record_pending(op, 0, &plan.actions[0]).unwrap();
    let a1 = j.record_pending(op, 1, &plan.actions[1]).unwrap();
    let after = FileStamp {
        size: 3,
        mtime_ns: 99,
    };
    j.mark_done(a0, Some(after)).unwrap();
    j.mark_skipped(a1, "conflict").unwrap();
    j.finish_operation(op, OperationStatus::Partial).unwrap();

    let actions = j.actions(op).unwrap();
    assert_eq!(
        actions.iter().map(|a| a.status).collect::<Vec<_>>(),
        [ActionStatus::Done, ActionStatus::Skipped]
    );
    assert_eq!(actions[0].after, Some(after));
    assert_eq!(actions[0].action, plan.actions[0]);
    assert_eq!(actions[1].reason.as_deref(), Some("conflict"));
    assert_eq!(actions[1].seq, 1);

    let rec = j.operation(op).unwrap().unwrap();
    assert_eq!(rec.status, OperationStatus::Partial);
    assert_eq!(rec.kind, OperationKind::Organize);
    assert_eq!(rec.action_count, 2);
    assert_eq!(rec.roots, vec![PathBuf::from("/r")]);
    assert_eq!(rec.dest, Some(PathBuf::from("/d")));
    assert!(rec.undone_by.is_none());
}

#[test]
fn record_skipped_never_creates_a_pending_row() {
    let mut j = Journal::open_in_memory().unwrap();
    let plan = plan_with(vec![Action::CreateDir {
        path: "/d/x".into(),
    }]);
    let op = j.begin_operation(&plan).unwrap();
    j.record_skipped(op, 0, &plan.actions[0], "already_existed")
        .unwrap();
    assert!(j.pending_actions().unwrap().is_empty());
    let rows = j.actions(op).unwrap();
    assert_eq!(rows[0].status, ActionStatus::Skipped);
    assert_eq!(rows[0].reason.as_deref(), Some("already_existed"));
}

#[test]
fn list_operations_newest_first_with_limit() {
    let mut j = Journal::open_in_memory().unwrap();
    for _ in 0..3 {
        j.begin_operation(&plan_with(vec![])).unwrap();
    }
    let ids: Vec<i64> = j
        .list_operations(2)
        .unwrap()
        .iter()
        .map(|o| o.id.0)
        .collect();
    assert_eq!(ids, [3, 2]);
}

#[test]
fn pending_actions_only_returns_pending() {
    let mut j = Journal::open_in_memory().unwrap();
    let plan = plan_with(vec![mv("/r/a", "/d/a"), mv("/r/b", "/d/b")]);
    let op = j.begin_operation(&plan).unwrap();
    let a0 = j.record_pending(op, 0, &plan.actions[0]).unwrap();
    let a1 = j.record_pending(op, 1, &plan.actions[1]).unwrap();
    j.mark_failed(a0, "boom").unwrap();
    let pending = j.pending_actions().unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].id, a1);
}

#[test]
fn garbage_file_is_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal.db");
    std::fs::write(&path, vec![0xA5u8; 4096]).unwrap();
    assert!(matches!(
        Journal::open(&path),
        Err(JournalError::Unavailable(_))
    ));
}

#[test]
fn reopening_is_idempotent() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal.db");
    {
        let mut j = Journal::open(&path).unwrap();
        j.begin_operation(&plan_with(vec![])).unwrap();
    }
    let j = Journal::open(&path).unwrap();
    assert_eq!(j.list_operations(10).unwrap().len(), 1);
    drop(j);
    assert_eq!(user_version(&path), 2);
}

#[test]
fn newer_schema_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal.db");
    drop(Journal::open(&path).unwrap());
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch("PRAGMA user_version = 99")
        .unwrap();
    assert!(matches!(
        Journal::open(&path),
        Err(JournalError::TooNew(99))
    ));
    assert!(matches!(
        Journal::open_read_only(&path),
        Err(JournalError::TooNew(99))
    ));
}

#[cfg(unix)]
#[test]
fn non_utf8_paths_survive() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;
    let weird = PathBuf::from(OsString::from_vec(b"/r/caf\xe9".to_vec()));
    let mut j = Journal::open_in_memory().unwrap();
    let mut plan = plan_with(vec![Action::CreateDir {
        path: weird.clone(),
    }]);
    plan.roots = vec![weird];
    let op = j.begin_operation(&plan).unwrap();
    j.record_pending(op, 0, &plan.actions[0]).unwrap();
    assert_eq!(j.actions(op).unwrap()[0].action, plan.actions[0]);
    assert_eq!(j.operation(op).unwrap().unwrap().roots, plan.roots);
}

#[cfg(unix)]
#[test]
fn read_only_open_works_on_read_only_db() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let path = data.join("journal.db");
    assert!(Journal::open_read_only(&path).unwrap().is_none());
    {
        let mut j = Journal::open(&path).unwrap();
        j.begin_operation(&plan_with(vec![])).unwrap();
    }
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o444)).unwrap();
    std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o555)).unwrap();
    let listed =
        Journal::open_read_only(&path).map(|j| j.unwrap().list_operations(10).unwrap().len());
    std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(listed.unwrap(), 1);
}

#[test]
fn session_takes_lock_before_journal() {
    let dir = tempfile::tempdir().unwrap();
    let lock_path = dir.path().join("data/apply.lock");
    let journal_path = dir.path().join("data/journal.db");
    let _held = ApplyLock::acquire(&lock_path).unwrap();
    let err = Session::open_at(&lock_path, &journal_path, &RealFs)
        .err()
        .unwrap();
    assert!(matches!(err, SessionError::Locked), "{err:?}");
    assert!(!journal_path.exists());
}

#[test]
fn session_opens_journal_when_lock_is_free() {
    let dir = tempfile::tempdir().unwrap();
    let lock_path = dir.path().join("data/apply.lock");
    let journal_path = dir.path().join("data/journal.db");
    let mut session = Session::open_at(&lock_path, &journal_path, &RealFs).unwrap();
    session
        .journal_mut()
        .begin_operation(&plan_with(vec![]))
        .unwrap();
    assert_eq!(session.journal().list_operations(5).unwrap().len(), 1);
    assert!(matches!(
        ApplyLock::acquire(&lock_path),
        Err(LockError::Busy)
    ));
    drop(session);
    assert!(ApplyLock::acquire(&lock_path).is_ok());
}

#[test]
fn apply_lock_is_exclusive() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("apply.lock");
    let first = ApplyLock::acquire(&path).unwrap();
    assert!(matches!(ApplyLock::acquire(&path), Err(LockError::Busy)));
    drop(first);
    assert!(ApplyLock::acquire(&path).is_ok());
}

#[cfg(feature = "test-util")]
#[test]
fn fail_writes_after_injects_unavailable() {
    let mut j = Journal::open_in_memory().unwrap();
    j.fail_writes_after(1);
    let plan = plan_with(vec![mv("/r/a", "/d/a")]);
    let op = j.begin_operation(&plan).unwrap();
    assert!(matches!(
        j.record_pending(op, 0, &plan.actions[0]),
        Err(JournalError::Unavailable(_))
    ));
}
