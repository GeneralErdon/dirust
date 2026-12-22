//! Build the plan that reverses a journaled operation.

use crate::execute::validate::{expected_undo_actions, has_pins_to_release};
use crate::journal::{ActionStatus, Journal, JournalError, OperationId};
use crate::plan::{OperationKind, PLAN_FORMAT_VERSION, Plan};

/// Why no undo plan could be built.
#[derive(thiserror::Error, Debug)]
pub enum UndoError {
    /// The journal has no undoable operation.
    #[error("nothing to undo")]
    NothingToUndo,
    /// No operation with this id.
    #[error("operation {} not found", .0.0)]
    NotFound(OperationId),
    /// Already fully undone.
    #[error("operation {} was already undone", .0.0)]
    AlreadyUndone(OperationId),
    /// Undo operations cannot be undone.
    #[error("operation {} is an undo and cannot be undone", .0.0)]
    IsUndo(OperationId),
    /// The journal could not be read.
    #[error(transparent)]
    Journal(#[from] JournalError),
}

/// Plan reversing `target` (or the latest undoable operation): inverses of its
/// `done` actions not yet reversed, in reverse order, with roots and dest swapped.
/// The plan has no actions when the operation only remembered hand placements;
/// applying it forgets them.
pub fn build_undo_plan(journal: &Journal, target: Option<OperationId>) -> Result<Plan, UndoError> {
    let target = match target {
        Some(id) => id,
        None => journal.latest_undoable()?.ok_or(UndoError::NothingToUndo)?,
    };
    let record = journal
        .operation(target)?
        .ok_or(UndoError::NotFound(target))?;
    if record.kind == OperationKind::Undo {
        return Err(UndoError::IsUndo(target));
    }
    if record.undone_by.is_some() {
        return Err(UndoError::AlreadyUndone(target));
    }
    if !journal
        .actions(target)?
        .iter()
        .any(|a| a.status == ActionStatus::Done)
    {
        return Err(UndoError::NothingToUndo);
    }
    let actions = expected_undo_actions(journal, target)?;
    if actions.is_empty() && !has_pins_to_release(journal, target)? {
        return Err(UndoError::AlreadyUndone(target));
    }
    let roots = match record.dest {
        Some(dest) => vec![dest],
        None => record.roots.clone(),
    };
    Ok(Plan {
        format_version: PLAN_FORMAT_VERSION,
        kind: OperationKind::Undo,
        roots,
        dest: record.roots.into_iter().next(),
        undo_of: Some(target.0),
        actions,
    })
}
