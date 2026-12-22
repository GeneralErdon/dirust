//! Crash recovery: resolve `pending` rows by looking at the filesystem.
//!
//! Called only from `Session::open`, after the apply lock is held, so it can
//! never interfere with a live apply.

use std::io;
use std::path::Path;

use serde::Serialize;

use super::{ActionId, ActionRecord, ActionStatus, Journal, JournalError, OperationStatus};
use crate::fsops::{EntryKind, FileSystem};
use crate::plan::{Action, FileStamp, temp_name_for};

/// Tolerance for mtime comparison (FAT/exFAT store 2-second resolution).
const MTIME_TOLERANCE_NS: i64 = 2_000_000_000;

/// One pending action resolved after a crash.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct Reconciled {
    /// The action row.
    pub action: ActionId,
    /// New status (`done` or `failed`).
    pub resolved_to: ActionStatus,
    /// Short snake_case explanation.
    pub note: &'static str,
}

fn present(fs: &dyn FileSystem, path: &Path) -> bool {
    // Unknown state counts as present: never conclude a file is gone on an error.
    fs.exists_no_follow(path).unwrap_or(true)
}

fn matches_stamp(now: FileStamp, planned: FileStamp) -> bool {
    now.size == planned.size
        && now.mtime_ns.abs_diff(planned.mtime_ns) <= MTIME_TOLERANCE_NS.unsigned_abs()
}

/// Remove a crashed cross-device copy, but only when its bytes are a prefix
/// of the source that still exists: a name alone does not prove we created
/// the file, and deleting a prefix of a present file loses no data. Anything
/// else is left in place (clutter, never data loss).
fn remove_leftover_copy(fs: &dyn FileSystem, from: &Path, tmp: &Path) {
    let Ok((EntryKind::File, tmp_stamp)) = fs.entry(tmp) else {
        return;
    };
    let Ok((EntryKind::File, from_stamp)) = fs.entry(from) else {
        return;
    };
    if tmp_stamp.size <= from_stamp.size && fs.is_prefix_of(tmp, from).unwrap_or(false) {
        let _ = fs.remove_file(tmp);
    }
}

/// Source and destination are both gone: if the verified copy survived under
/// its temp name (the rename into place was lost in a crash, the source
/// removal was not), move it into place. The copy kept the source's size and
/// mtime, so a matching stamp identifies it; renaming never loses data.
fn finish_from_temp(
    fs: &dyn FileSystem,
    tmp: &Path,
    to: &Path,
    planned: FileStamp,
) -> Option<FileStamp> {
    match fs.entry(tmp) {
        Ok((EntryKind::File, now)) if matches_stamp(now, planned) => {
            fs.rename_noreplace(tmp, to).ok()?;
            let _ = fs.sync_dir(to.parent()?);
            Some(now)
        }
        _ => None,
    }
}

fn resolve(
    fs: &dyn FileSystem,
    row: &ActionRecord,
) -> (ActionStatus, Option<FileStamp>, &'static str) {
    match &row.action {
        Action::Move {
            from, to, stamp, ..
        } => {
            let from_present = present(fs, from);
            let tmp = to
                .parent()
                .map(|parent| parent.join(temp_name_for(row.operation.0, row.seq)));
            if from_present && let Some(tmp) = &tmp {
                remove_leftover_copy(fs, from, tmp);
            }
            let target = fs.entry(to);
            match (from_present, target) {
                (false, Ok((EntryKind::File, now))) if matches_stamp(now, *stamp) => {
                    (ActionStatus::Done, Some(now), "move_completed")
                }
                (false, Ok(_)) => (ActionStatus::Failed, None, "to_mismatch"),
                (false, Err(e)) if e.kind() == io::ErrorKind::NotFound => {
                    match tmp.and_then(|tmp| finish_from_temp(fs, &tmp, to, *stamp)) {
                        Some(now) => (ActionStatus::Done, Some(now), "move_completed_from_temp"),
                        None => (ActionStatus::Failed, None, "both_missing"),
                    }
                }
                (false, Err(_)) => (ActionStatus::Failed, None, "to_mismatch"),
                (true, Err(e)) if e.kind() == io::ErrorKind::NotFound => {
                    (ActionStatus::Failed, None, "not_started")
                }
                (true, _) => (ActionStatus::Failed, None, "both_present"),
            }
        }
        Action::CreateDir { path } => match fs.entry(path) {
            Ok((EntryKind::Dir, _)) => (ActionStatus::Done, None, "dir_created"),
            _ => (ActionStatus::Failed, None, "dir_missing"),
        },
        Action::RemoveEmptyDir { path } => {
            if present(fs, path) {
                (ActionStatus::Failed, None, "dir_present")
            } else {
                (ActionStatus::Done, None, "dir_removed")
            }
        }
        Action::Pin { path, stamp } => match fs.entry(path) {
            Ok((EntryKind::File, now)) if now == *stamp => {
                (ActionStatus::Done, Some(now), "pin_recorded")
            }
            _ => (ActionStatus::Skipped, None, "pin_changed"),
        },
    }
}

/// Resolve every `pending` action, then mark `running` operations with no
/// pending rows left as `stopped`.
pub fn reconcile(
    journal: &mut Journal,
    fs: &dyn FileSystem,
) -> Result<Vec<Reconciled>, JournalError> {
    let mut fixed = Vec::new();
    for row in journal.pending_actions()? {
        let (status, after, note) = resolve(fs, &row);
        journal.resolve_pending(row.id, status, after, note)?;
        fixed.push(Reconciled {
            action: row.id,
            resolved_to: status,
            note,
        });
    }
    for op in journal.running_without_pending()? {
        journal.finish_operation(op, OperationStatus::Stopped)?;
    }
    Ok(fixed)
}
