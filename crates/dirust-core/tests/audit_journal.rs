#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Auditor: journal hostility, write-ahead and durability ordering.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

mod common;

use common::{World, exists};
use dirust_core::execute::{ApplyError, ApplyReport};
use dirust_core::fsops::faulty::{Fault, FaultyFs, FsOp};
use dirust_core::fsops::{Copied, EntryKind, FileIdentity, FileSystem, RealFs};
use dirust_core::journal::{ActionStatus, Journal};
use dirust_core::plan::{Action, FileStamp, Plan, temp_name_for};
use dirust_core::progress::{CancelToken, NoProgress};
use dirust_core::session::{Session, SessionError};
use dirust_core::undo::build_undo_plan;
use rusqlite::{Connection, OpenFlags};

fn run(
    w: &World,
    fs: &dyn FileSystem,
    s: &mut Session,
    plan: &Plan,
) -> Result<ApplyReport, ApplyError> {
    w.run_with(fs, s, plan, &NoProgress, &CancelToken::default())
}

/// `w.plan()` without its actions (it stamps both files, which may have moved).
fn base_plan(w: &World) -> Plan {
    Plan {
        format_version: dirust_core::plan::PLAN_FORMAT_VERSION,
        kind: dirust_core::plan::OperationKind::Organize,
        roots: vec![w.root.clone()],
        dest: Some(w.sorted.clone()),
        undo_of: None,
        actions: Vec::new(),
    }
}

fn untouched(w: &World) -> bool {
    exists(&w.root.join("a.txt")) && exists(&w.root.join("b.jpg")) && !exists(&w.sorted)
}

/// Create the journal (schema) by opening and closing one session.
fn init_journal(w: &World) {
    drop(w.session(&RealFs));
}

// ------------------------------------------------------------ journal unusable

#[test]
fn journal_write_locked_by_another_process_at_open_is_unavailable() {
    let w = World::new();
    init_journal(&w);
    let other = Connection::open(w.journal_path()).unwrap();
    other
        .execute_batch("BEGIN EXCLUSIVE; CREATE TABLE intruder(x);")
        .unwrap();

    let err = Session::open_at(&w.lock_path(), &w.journal_path(), &RealFs).unwrap_err();
    assert!(
        matches!(err, SessionError::Journal(_)),
        "expected a journal error, got {err:?}"
    );
    assert!(untouched(&w));
}

#[test]
fn journal_write_locked_mid_session_stops_before_any_move() {
    let w = World::new();
    let mut s = w.session(&RealFs);
    let plan = w.plan();
    let other = Connection::open(w.journal_path()).unwrap();
    other
        .execute_batch("BEGIN EXCLUSIVE; CREATE TABLE intruder(x);")
        .unwrap();

    let result = run(&w, &RealFs, &mut s, &plan);
    assert!(
        matches!(result, Err(ApplyError::Journal(_))),
        "expected ApplyError::Journal, got {result:?}"
    );
    assert!(
        untouched(&w),
        "nothing may move while the journal is locked"
    );
    other.execute_batch("ROLLBACK").unwrap();
    assert!(s.journal().list_operations(10).unwrap().is_empty());
}

#[test]
fn history_reads_while_a_writer_holds_the_journal() {
    let w = World::new();
    {
        let mut s = w.session(&RealFs);
        run(&w, &RealFs, &mut s, &w.plan()).unwrap();
    }
    let other = Connection::open(w.journal_path()).unwrap();
    other
        .execute_batch("BEGIN EXCLUSIVE; CREATE TABLE intruder(x);")
        .unwrap();
    let ro = Journal::open_read_only(&w.journal_path()).unwrap().unwrap();
    assert_eq!(ro.list_operations(10).unwrap().len(), 1);
}

#[cfg(unix)]
fn running_as_root(dir: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let probe = dir.join("root-probe");
    fs::write(&probe, b"x").unwrap();
    fs::set_permissions(&probe, fs::Permissions::from_mode(0o444)).unwrap();
    let writable = fs::OpenOptions::new().append(true).open(&probe).is_ok();
    fs::set_permissions(&probe, fs::Permissions::from_mode(0o644)).unwrap();
    fs::remove_file(&probe).unwrap();
    writable
}

#[cfg(unix)]
#[test]
fn read_only_journal_file_never_lets_a_move_through() {
    use std::os::unix::fs::PermissionsExt;
    let w = World::new();
    if running_as_root(&w.base) {
        return;
    }
    init_journal(&w);
    for suffix in ["", "-wal", "-shm"] {
        let p = PathBuf::from(format!("{}{suffix}", w.journal_path().display()));
        if p.exists() {
            fs::set_permissions(&p, fs::Permissions::from_mode(0o444)).unwrap();
        }
    }
    let outcome = Session::open_at(&w.lock_path(), &w.journal_path(), &RealFs)
        .map_err(|e| format!("{e:?}"))
        .and_then(|mut s| run(&w, &RealFs, &mut s, &w.plan()).map_err(|e| format!("{e:?}")));
    assert!(
        outcome.is_err(),
        "apply succeeded with a read-only journal: {outcome:?}"
    );
    assert!(untouched(&w));
}

/// Spec §5.10: every action is journaled before it touches disk, so it can be
/// reconciled and undone. If the journal file disappears while a session is
/// open, the records must not silently go to an unlinked inode.
#[cfg(unix)]
#[test]
fn journal_deleted_mid_session_is_detected_or_records_survive() {
    let w = World::new();
    let mut s = w.session(&RealFs);
    for suffix in ["", "-wal", "-shm"] {
        let _ = fs::remove_file(format!("{}{suffix}", w.journal_path().display()));
    }
    let plan = w.plan();
    match run(&w, &RealFs, &mut s, &plan) {
        Err(_) => assert!(untouched(&w), "apply failed but files moved"),
        Ok(report) => {
            drop(s);
            let fresh = Journal::open_read_only(&w.journal_path()).unwrap();
            let ops = fresh
                .map(|j| j.list_operations(10).unwrap())
                .unwrap_or_default();
            assert!(
                ops.iter().any(|o| o.id == report.operation),
                "files were moved ({:?}) but the journal at {} has no record of operation {:?}: the moves can never be undone",
                report.status,
                w.journal_path().display(),
                report.operation
            );
        }
    }
}

// ------------------------------------------------------------ reconcile edge cases

/// A file that merely carries the temp name was never created by this action:
/// reconcile must not delete it (anti-goal: never delete an unapproved file).
#[test]
fn reconcile_never_deletes_a_preexisting_file_with_the_temp_name() {
    let w = World::new();
    fs::create_dir(&w.sorted).unwrap();
    let squatter = w.sorted.join(temp_name_for(1, 0));
    fs::write(&squatter, b"user data that only looks like a temp file").unwrap();
    let from = w.root.join("a.txt");
    let plan = Plan {
        actions: vec![w.mv("a.txt")],
        ..base_plan(&w)
    };
    {
        let faulty = FaultyFs::new(RealFs);
        faulty.inject(Fault::RenameCrossesDevices { from: from.clone() });
        let mut s = w.session(&faulty);
        // begin + record_pending succeed; the outcome write (mark_failed) fails.
        s.journal_mut().fail_writes_after(2);
        let r = run(&w, &faulty, &mut s, &plan);
        assert!(matches!(r, Err(ApplyError::Journal(_))), "{r:?}");
    }
    assert!(
        exists(&squatter),
        "the copy step must not touch the squatter"
    );
    let s = w.session(&RealFs); // reconcile
    assert!(exists(&from));
    assert!(
        exists(&squatter),
        "reconcile deleted a pre-existing file it did not create: {squatter:?} (reconciled: {:?})",
        s.reconciled()
    );
}

/// After an undo whose last write failed (or a crash at the end of an undo),
/// the target is fully reversed but `undone_by` was never set. Plain
/// `dirust undo` must then move on to the previous operation, not get stuck.
#[test]
fn fully_reversed_operation_does_not_block_plain_undo() {
    let w = World::new();
    let mut s = w.session(&RealFs);
    let op1 = run(
        &w,
        &RealFs,
        &mut s,
        &Plan {
            actions: vec![
                Action::CreateDir {
                    path: w.sorted.clone(),
                },
                w.mv("a.txt"),
            ],
            ..base_plan(&w)
        },
    )
    .unwrap()
    .operation;
    let op2 = run(
        &w,
        &RealFs,
        &mut s,
        &Plan {
            actions: vec![w.mv("b.jpg")],
            ..base_plan(&w)
        },
    )
    .unwrap()
    .operation;

    let undo2 = build_undo_plan(s.journal(), Some(op2)).unwrap();
    assert_eq!(undo2.actions.len(), 1);
    // begin, record_pending, mark_done succeed; finish_operation fails.
    s.journal_mut().fail_writes_after(3);
    assert!(run(&w, &RealFs, &mut s, &undo2).is_err());
    drop(s);
    assert!(exists(&w.root.join("b.jpg")), "op2 was physically reversed");

    let s = w.session(&RealFs); // reconcile
    let record2 = s.journal().operation(op2).unwrap().unwrap();
    let next = build_undo_plan(s.journal(), None);
    assert!(
        matches!(&next, Ok(p) if p.undo_of == Some(op1.0)),
        "after op2 was fully reversed, `undo` should target op1; got {next:?} (op2 undone_by = {:?})",
        record2.undone_by
    );
}

/// Reconcile of a crashed undo's last action must also complete the target.
#[test]
fn crash_on_last_undo_action_still_marks_target_undone() {
    let w = World::new();
    let mut s = w.session(&RealFs);
    let op = run(&w, &RealFs, &mut s, &w.plan()).unwrap().operation;
    let undo = build_undo_plan(s.journal(), Some(op)).unwrap();
    // Apply all but the last undo action, then simulate a crash on the last one:
    // the row is pending and the disk change happened.
    let last = undo.actions.len() - 1;
    let undo_op = s.journal_mut().begin_operation(&undo).unwrap();
    for (seq, action) in undo.actions.iter().enumerate() {
        let seq32 = u32::try_from(seq).unwrap();
        let id = s
            .journal_mut()
            .record_pending(undo_op, seq32, action)
            .unwrap();
        match action {
            Action::Move { from, to, .. } => fs::rename(from, to).unwrap(),
            Action::RemoveEmptyDir { path } => fs::remove_dir(path).unwrap(),
            Action::CreateDir { path } => fs::create_dir(path).unwrap(),
            _ => unreachable!(),
        }
        if seq != last {
            let after = match action {
                Action::Move { to, .. } => Some(RealFs.entry(to).unwrap().1),
                _ => None,
            };
            s.journal_mut().mark_done(id, after).unwrap();
        }
    }
    drop(s);
    let s = w.session(&RealFs); // reconcile resolves the last row to done
    assert_eq!(s.reconciled().len(), 1);
    assert_eq!(s.reconciled()[0].resolved_to, ActionStatus::Done);
    let latest = s.journal().latest_undoable().unwrap();
    assert_ne!(
        latest,
        Some(op),
        "operation {op:?} is fully reversed on disk and in the journal but is still the latest undoable"
    );
}

// ------------------------------------------------------------ write-ahead

/// Wraps a filesystem and, at every mutating call, checks in a separate read-only
/// connection that the journal already holds exactly one `pending` row.
struct PeekFs<'a> {
    inner: &'a dyn FileSystem,
    journal: PathBuf,
    seen: Mutex<Vec<(&'static str, PathBuf, i64)>>,
}

impl PeekFs<'_> {
    fn peek(&self, op: &'static str, path: &Path) {
        let conn =
            Connection::open_with_flags(&self.journal, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let pending: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM actions WHERE status = 'pending'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        self.seen
            .lock()
            .unwrap()
            .push((op, path.to_path_buf(), pending));
    }
}

impl FileSystem for PeekFs<'_> {
    fn entry(&self, path: &Path) -> io::Result<(EntryKind, FileStamp)> {
        self.inner.entry(path)
    }
    fn identity(&self, path: &Path) -> io::Result<FileIdentity> {
        self.inner.identity(path)
    }
    fn dir_mode(&self, path: &Path) -> io::Result<Option<u32>> {
        self.inner.dir_mode(path)
    }
    fn create_dir_with_mode(&self, path: &Path, mode: u32) -> io::Result<()> {
        self.peek("create_dir", path);
        self.inner.create_dir_with_mode(path, mode)
    }
    fn exists_no_follow(&self, path: &Path) -> io::Result<bool> {
        self.inner.exists_no_follow(path)
    }
    fn create_dir(&self, path: &Path) -> io::Result<()> {
        self.peek("create_dir", path);
        self.inner.create_dir(path)
    }
    fn rename_noreplace(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.peek("rename", from);
        self.inner.rename_noreplace(from, to)
    }
    fn copy_preserving(&self, from: &Path, to: &Path) -> io::Result<Copied> {
        self.peek("copy", from);
        self.inner.copy_preserving(from, to)
    }
    fn hash_file(&self, path: &Path) -> io::Result<blake3::Hash> {
        self.inner.hash_file(path)
    }
    fn is_prefix_of(&self, part: &Path, full: &Path) -> io::Result<bool> {
        self.inner.is_prefix_of(part, full)
    }
    fn remove_file(&self, path: &Path) -> io::Result<()> {
        self.peek("remove_file", path);
        self.inner.remove_file(path)
    }
    fn remove_empty_dir(&self, path: &Path) -> io::Result<()> {
        self.peek("remove_dir", path);
        self.inner.remove_empty_dir(path)
    }
    fn sync_dir(&self, path: &Path) -> io::Result<()> {
        self.inner.sync_dir(path)
    }
    fn canonicalize(&self, path: &Path) -> io::Result<PathBuf> {
        self.inner.canonicalize(path)
    }
}

#[test]
fn every_disk_change_happens_with_its_row_already_pending() {
    let w = World::new();
    fs::create_dir(w.root.join("empty")).unwrap();
    let faulty = FaultyFs::new(RealFs);
    faulty.inject(Fault::RenameCrossesDevices {
        from: w.root.join("b.jpg"),
    });
    let peek = PeekFs {
        inner: &faulty,
        journal: w.journal_path(),
        seen: Mutex::new(Vec::new()),
    };
    let mut plan = w.plan();
    plan.actions.push(Action::RemoveEmptyDir {
        path: w.root.join("empty"),
    });
    let mut s = w.session(&RealFs);
    run(&w, &peek, &mut s, &plan).unwrap();
    let undo = build_undo_plan(s.journal(), None).unwrap();
    run(&w, &peek, &mut s, &undo).unwrap();

    let seen = peek.seen.lock().unwrap();
    assert!(seen.len() >= 8, "too few mutations observed: {seen:?}");
    for (op, path, pending) in seen.iter() {
        assert_eq!(
            *pending, 1,
            "{op} {path:?} ran with {pending} pending row(s)"
        );
    }
}

// ------------------------------------------------------------ durability ordering

fn position(calls: &[(FsOp, PathBuf)], op: FsOp, path: &Path) -> usize {
    calls
        .iter()
        .position(|(o, p)| *o == op && p == path)
        .unwrap_or_else(|| panic!("no {op:?} {path:?} in {calls:#?}"))
}

#[test]
fn cross_device_sequence_is_copy_hash_rename_sync_remove() {
    let w = World::new();
    fs::create_dir(&w.sorted).unwrap();
    let from = w.root.join("a.txt");
    let to = w.sorted.join("a.txt");
    let tmp = w.sorted.join(temp_name_for(1, 0));
    let faulty = FaultyFs::new(RealFs);
    faulty.inject(Fault::RenameCrossesDevices { from: from.clone() });
    let mut s = w.session(&faulty);
    let plan = Plan {
        actions: vec![w.mv("a.txt")],
        ..base_plan(&w)
    };
    run(&w, &faulty, &mut s, &plan).unwrap();
    let calls = faulty.calls();

    let copy = position(&calls, FsOp::Copy, &from);
    let hash_src = position(&calls, FsOp::Hash, &from);
    let hash_tmp = position(&calls, FsOp::Hash, &tmp);
    let renames: Vec<usize> = calls
        .iter()
        .enumerate()
        .filter(|(_, (o, p))| *o == FsOp::Rename && *p == tmp)
        .map(|(i, _)| i)
        .collect();
    assert_eq!(renames.len(), 1, "{calls:#?}");
    let rename = renames[0];
    let sync = position(&calls, FsOp::SyncDir, &w.sorted);
    let remove = position(&calls, FsOp::RemoveFile, &from);
    assert!(copy < hash_src && copy < hash_tmp, "{calls:#?}");
    assert!(hash_src < rename && hash_tmp < rename, "{calls:#?}");
    assert!(rename < sync, "{calls:#?}");
    assert!(sync < remove, "{calls:#?}");
    assert_eq!(
        calls.iter().filter(|(o, _)| *o == FsOp::RemoveFile).count(),
        1,
        "only the source is removed: {calls:#?}"
    );
    assert!(exists(&to) && !exists(&from) && !exists(&tmp));
}

/// The plan's promise: "the source is removed only after the destination entry
/// is durable". When the destination folder was itself created by this plan,
/// its own entry in its parent must be synced too, or a power loss can drop the
/// folder (and the only copy of the file) while the source removal persists.
#[test]
fn cross_device_into_new_folder_syncs_the_folder_entry_before_removing_source() {
    let w = World::new();
    let from = w.root.join("a.txt");
    let faulty = FaultyFs::new(RealFs);
    faulty.inject(Fault::RenameCrossesDevices { from: from.clone() });
    let mut s = w.session(&faulty);
    let plan = Plan {
        actions: vec![
            Action::CreateDir {
                path: w.sorted.clone(),
            },
            w.mv("a.txt"),
        ],
        ..base_plan(&w)
    };
    run(&w, &faulty, &mut s, &plan).unwrap();
    let calls = faulty.calls();
    let remove = position(&calls, FsOp::RemoveFile, &from);
    let parent_synced = calls[..remove]
        .iter()
        .any(|(o, p)| *o == FsOp::SyncDir && p == &w.root);
    assert!(
        parent_synced,
        "source removed before the new folder {:?} was made durable in {:?}:\n{calls:#?}",
        w.sorted, w.root
    );
}

#[test]
fn verify_failure_never_removes_the_source() {
    let w = World::new();
    fs::create_dir(&w.sorted).unwrap();
    let from = w.root.join("a.txt");
    let faulty = FaultyFs::new(RealFs);
    faulty.inject(Fault::RenameCrossesDevices { from: from.clone() });
    faulty.inject(Fault::CorruptCopy);
    let mut s = w.session(&faulty);
    let plan = Plan {
        actions: vec![w.mv("a.txt")],
        ..base_plan(&w)
    };
    let report = run(&w, &faulty, &mut s, &plan).unwrap();
    assert!(
        !faulty
            .calls()
            .iter()
            .any(|(o, p)| *o == FsOp::RemoveFile && p == &from)
    );
    assert_eq!(fs::read(&from).unwrap(), b"alpha");
    assert_eq!(
        s.journal().actions(report.operation).unwrap()[0].status,
        ActionStatus::Skipped
    );
}
