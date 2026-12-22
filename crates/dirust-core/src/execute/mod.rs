//! Applying plans: validate, check freshness, journal each action, apply.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::fsops::mover::{MoveError, MoveOutcome, move_file};
use crate::fsops::{EntryKind, FileSystem};
use crate::journal::{ActionId, Journal, JournalError, OperationId, OperationStatus};
use crate::paths::ProtectedPaths;
use crate::plan::{Action, FileStamp, OperationKind, Plan, temp_name_for};
use crate::progress::{CancelToken, Event, ProgressSink};
use crate::session::Session;

pub mod validate;

use validate::{ValidationError, expected_undo_actions, validate};

/// Everything `apply` needs. Holding a [`Session`] proves the apply lock is held.
pub struct ApplyContext<'a> {
    /// Filesystem to act on.
    pub fs: &'a dyn FileSystem,
    /// Lock + journal.
    pub session: &'a mut Session,
    /// Paths never to touch.
    pub protected: &'a ProtectedPaths,
    /// Progress receiver.
    pub progress: &'a dyn ProgressSink,
    /// Cancellation flag.
    pub cancel: &'a CancelToken,
}

/// Result of an apply that started.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct ApplyReport {
    /// Journal id of the operation.
    pub operation: OperationId,
    /// Final status.
    pub status: OperationStatus,
    /// One outcome per attempted action, in order.
    pub outcomes: Vec<ActionOutcome>,
    /// Moves (`seq`) whose file lost extended attributes such as tags,
    /// because the destination's filesystem does not keep them.
    pub attributes_lost: Vec<u32>,
}

/// What happened to one action.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ActionOutcome {
    /// Applied.
    Done {
        /// Position in the plan.
        seq: u32,
    },
    /// Already in the requested state (dir existed / was absent).
    Unchanged {
        /// Position in the plan.
        seq: u32,
    },
    /// Not applied, for a known reason.
    Skipped {
        /// Position in the plan.
        seq: u32,
        /// Why.
        reason: SkipReason,
    },
    /// Attempted and failed.
    Failed {
        /// Position in the plan.
        seq: u32,
        /// Error message.
        error: String,
    },
}

impl ActionOutcome {
    /// Position in the plan.
    pub fn seq(&self) -> u32 {
        match self {
            ActionOutcome::Done { seq }
            | ActionOutcome::Unchanged { seq }
            | ActionOutcome::Skipped { seq, .. }
            | ActionOutcome::Failed { seq, .. } => *seq,
        }
    }
}

/// Why an action was skipped.
#[derive(Serialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SkipReason {
    /// Something already exists at the target.
    DestinationExists,
    /// The source is gone.
    SourceMissing,
    /// The source's size or mtime changed.
    SourceChanged,
    /// The source is not a regular file (symlink, dir…).
    NotARegularFile,
    /// The directory to remove is not empty.
    DirNotEmpty,
    /// A cross-device copy did not match the source.
    VerifyFailed,
}

impl SkipReason {
    /// Stable snake_case name, as journaled.
    pub fn as_str(self) -> &'static str {
        match self {
            SkipReason::DestinationExists => "destination_exists",
            SkipReason::SourceMissing => "source_missing",
            SkipReason::SourceChanged => "source_changed",
            SkipReason::NotARegularFile => "not_a_regular_file",
            SkipReason::DirNotEmpty => "dir_not_empty",
            SkipReason::VerifyFailed => "verify_failed",
        }
    }
}

/// Apply refused or interrupted.
#[derive(thiserror::Error, Debug)]
pub enum ApplyError {
    /// The plan breaks the rules of its kind; nothing was applied.
    #[error("plan rejected: {0}")]
    Invalid(#[from] ValidationError),
    /// A source changed since planning; nothing was applied.
    #[error("plan is stale: {} changed since it was planned", path.display())]
    StalePlan {
        /// The changed source.
        path: PathBuf,
    },
    /// The journal failed; apply stopped immediately (progress is in the journal).
    #[error(transparent)]
    Journal(#[from] JournalError),
}

/// Freshness of a planned move's source.
fn source_check(fs: &dyn FileSystem, from: &Path, stamp: FileStamp) -> Result<(), SkipReason> {
    match fs.entry(from) {
        Ok((EntryKind::File, now)) if now == stamp => Ok(()),
        Ok((EntryKind::File, _)) => Err(SkipReason::SourceChanged),
        Ok(_) => Err(SkipReason::NotARegularFile),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Err(SkipReason::SourceMissing),
        Err(_) => Err(SkipReason::SourceChanged),
    }
}

/// Validate, check freshness and apply `plan`, journaling every step (spec §5.4, §5.9, §5.10).
pub fn apply(plan: &Plan, ctx: ApplyContext<'_>) -> Result<ApplyReport, ApplyError> {
    let ApplyContext {
        fs,
        session,
        protected,
        progress,
        cancel,
    } = ctx;
    validate(plan, protected, session.journal(), fs)?;

    if plan.kind == OperationKind::Organize {
        for action in &plan.actions {
            let (Action::Move {
                from: path, stamp, ..
            }
            | Action::Pin { path, stamp }) = action
            else {
                continue;
            };
            if source_check(fs, path, *stamp).is_err() {
                return Err(ApplyError::StalePlan { path: path.clone() });
            }
        }
    }

    let journal = session.journal_mut();
    let dir_modes = match plan.undo_of {
        Some(target) => journal.removed_dir_modes(OperationId(target))?,
        None => HashMap::new(),
    };
    let op = journal.begin_operation(plan)?;
    progress.on_event(Event::Started {
        total: plan.actions.len(),
    });

    let mut runner = Runner {
        fs,
        journal,
        op,
        dir_modes,
        attributes_lost: Vec::new(),
        kind: plan.kind,
        outcomes: Vec::with_capacity(plan.actions.len()),
    };
    let mut stopped = false;
    let mut cancelled = false;
    for (index, action) in plan.actions.iter().enumerate() {
        if cancel.is_cancelled() {
            cancelled = true;
            break;
        }
        let seq = u32::try_from(index).unwrap_or(u32::MAX);
        progress.on_event(Event::ActionStarted { seq, action });
        let step = runner.run(seq, action)?;
        if let Some(outcome) = runner.outcomes.last() {
            progress.on_event(Event::ActionFinished { seq, outcome });
        }
        if step == Step::Stop {
            stopped = true;
            break;
        }
    }
    // A cancel requested during the last action still counts.
    cancelled |= !stopped && cancel.is_cancelled() && runner.outcomes.len() < plan.actions.len();

    let troubled = runner.outcomes.iter().any(|o| {
        matches!(
            o,
            ActionOutcome::Skipped { .. } | ActionOutcome::Failed { .. }
        )
    });
    let status = if cancelled {
        OperationStatus::Cancelled
    } else if stopped {
        OperationStatus::Stopped
    } else if troubled {
        OperationStatus::Partial
    } else {
        OperationStatus::Completed
    };
    let (outcomes, attributes_lost) = (runner.outcomes, runner.attributes_lost);
    let journal = session.journal_mut();
    journal.finish_operation(op, status)?;

    if plan.kind == OperationKind::Undo
        && let Some(target) = plan.undo_of.map(OperationId)
        && expected_undo_actions(journal, target)?.is_empty()
    {
        journal.set_undone_by(target, op)?;
    }

    progress.on_event(Event::Finished);
    Ok(ApplyReport {
        operation: op,
        status,
        outcomes,
        attributes_lost,
    })
}

/// Set `undone_by` on every operation that is fully reversed but unmarked,
/// e.g. because the undo crashed or its last journal write failed. Runs when
/// a session opens, right after reconcile.
pub(crate) fn mark_fully_undone(journal: &mut Journal) -> Result<(), JournalError> {
    for (target, undo) in journal.unmarked_undo_targets()? {
        if expected_undo_actions(journal, target)?.is_empty() {
            journal.set_undone_by(target, undo)?;
        }
    }
    Ok(())
}

#[derive(PartialEq, Eq)]
enum Step {
    Continue,
    Stop,
}

struct Runner<'a> {
    fs: &'a dyn FileSystem,
    journal: &'a mut Journal,
    op: OperationId,
    kind: OperationKind,
    /// Permission bits of the folders an undo brings back.
    dir_modes: HashMap<PathBuf, u32>,
    outcomes: Vec<ActionOutcome>,
    attributes_lost: Vec<u32>,
}

impl Runner<'_> {
    fn push(&mut self, outcome: ActionOutcome, step: Step) -> Result<Step, ApplyError> {
        self.outcomes.push(outcome);
        Ok(step)
    }

    /// Journal an action that needs no disk change. In an undo, the reversal's
    /// end state already holds, so it counts as done; elsewhere it's a skip.
    fn unchanged(&mut self, seq: u32, action: &Action, reason: &str) -> Result<Step, ApplyError> {
        if self.kind == OperationKind::Undo {
            let id = self.journal.record_pending(self.op, seq, action)?;
            self.journal.mark_done(id, None)?;
        } else {
            self.journal.record_skipped(self.op, seq, action, reason)?;
        }
        self.push(ActionOutcome::Unchanged { seq }, Step::Continue)
    }

    fn skipped(&mut self, id: ActionId, seq: u32, reason: SkipReason) -> Result<Step, ApplyError> {
        self.journal.mark_skipped(id, reason.as_str())?;
        self.push(ActionOutcome::Skipped { seq, reason }, Step::Continue)
    }

    fn failed(
        &mut self,
        id: ActionId,
        seq: u32,
        error: &io::Error,
        step: Step,
    ) -> Result<Step, ApplyError> {
        let error = error.to_string();
        self.journal.mark_failed(id, &error)?;
        self.push(ActionOutcome::Failed { seq, error }, step)
    }

    fn done(
        &mut self,
        id: ActionId,
        seq: u32,
        after: Option<FileStamp>,
    ) -> Result<Step, ApplyError> {
        self.journal.mark_done(id, after)?;
        self.push(ActionOutcome::Done { seq }, Step::Continue)
    }

    fn run(&mut self, seq: u32, action: &Action) -> Result<Step, ApplyError> {
        match action {
            Action::CreateDir { path } => self.create_dir(seq, action, path),
            Action::Move {
                from, to, stamp, ..
            } => self.move_one(seq, action, from, to, *stamp),
            Action::RemoveEmptyDir { path } => self.remove_dir(seq, action, path),
            Action::Pin { path, stamp } => self.pin(seq, action, path, *stamp),
        }
    }

    /// Record a hand placement: nothing moves; the journal pins the file.
    fn pin(
        &mut self,
        seq: u32,
        action: &Action,
        path: &Path,
        stamp: FileStamp,
    ) -> Result<Step, ApplyError> {
        let id = self.journal.record_pending(self.op, seq, action)?;
        if let Err(reason) = source_check(self.fs, path, stamp) {
            return self.skipped(id, seq, reason);
        }
        self.done(id, seq, Some(stamp))
    }

    fn create_dir(&mut self, seq: u32, action: &Action, path: &Path) -> Result<Step, ApplyError> {
        // lstat before journaling: a pre-existing dir never gets a pending row,
        // so neither undo nor reconcile can ever remove a dir we didn't create.
        let existing = match self.fs.entry(path) {
            Ok((kind, _)) => Ok(Some(kind)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        };
        match existing {
            Ok(Some(EntryKind::Dir)) => self.unchanged(seq, action, "already_existed"),
            Ok(Some(_)) => {
                let id = self.journal.record_pending(self.op, seq, action)?;
                let err = io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "a non-directory exists at this path",
                );
                self.failed(id, seq, &err, Step::Stop)
            }
            Err(e) => {
                let id = self.journal.record_pending(self.op, seq, action)?;
                self.failed(id, seq, &e, Step::Stop)
            }
            Ok(None) => {
                let id = self.journal.record_pending(self.op, seq, action)?;
                let created = match self.dir_modes.get(path) {
                    Some(&mode) => self.fs.create_dir_with_mode(path, mode),
                    None => self.fs.create_dir(path),
                };
                if let Err(e) = created {
                    return self.failed(id, seq, &e, Step::Stop);
                }
                // Make the new entry durable in its parent before anything is
                // moved into it: a cross-device move removes the source once
                // the file is durable, which is worthless if the folder is not.
                if let Some(parent) = path.parent()
                    && let Err(e) = self.fs.sync_dir(parent)
                {
                    let _ = self.fs.remove_empty_dir(path);
                    return self.failed(id, seq, &e, Step::Stop);
                }
                self.done(id, seq, None)
            }
        }
    }

    fn move_one(
        &mut self,
        seq: u32,
        action: &Action,
        from: &Path,
        to: &Path,
        stamp: FileStamp,
    ) -> Result<Step, ApplyError> {
        let id = self.journal.record_pending(self.op, seq, action)?;
        if let Err(reason) = source_check(self.fs, from, stamp) {
            return self.skipped(id, seq, reason);
        }
        match move_file(self.fs, from, to, &temp_name_for(self.op.0, seq)) {
            Ok(outcome) => {
                if matches!(outcome, MoveOutcome::CopiedAcrossDevices(c) if c.attributes_lost) {
                    self.attributes_lost.push(seq);
                }
                let after = self.fs.entry(to).map(|(_, s)| s).unwrap_or(stamp);
                self.done(id, seq, Some(after))
            }
            Err(MoveError::AlreadyExists) => self.skipped(id, seq, SkipReason::DestinationExists),
            Err(MoveError::SourceChanged) => self.skipped(id, seq, SkipReason::SourceChanged),
            Err(MoveError::VerifyFailed) => self.skipped(id, seq, SkipReason::VerifyFailed),
            Err(MoveError::Io(e)) => self.failed(id, seq, &e, Step::Continue),
        }
    }

    fn remove_dir(&mut self, seq: u32, action: &Action, path: &Path) -> Result<Step, ApplyError> {
        match self.fs.exists_no_follow(path) {
            Ok(false) => return self.unchanged(seq, action, "already_absent"),
            Ok(true) => {}
            Err(e) => {
                let id = self.journal.record_pending(self.op, seq, action)?;
                return self.failed(id, seq, &e, Step::Continue);
            }
        }
        let mode = match self.fs.dir_mode(path) {
            Ok(mode) => mode,
            Err(e) => {
                let id = self.journal.record_pending(self.op, seq, action)?;
                return self.failed(id, seq, &e, Step::Continue);
            }
        };
        let id = self
            .journal
            .record_pending_removal(self.op, seq, action, mode)?;
        match self.fs.remove_empty_dir(path) {
            Ok(()) => self.done(id, seq, None),
            Err(e) if e.kind() == io::ErrorKind::DirectoryNotEmpty => {
                self.skipped(id, seq, SkipReason::DirNotEmpty)
            }
            Err(e) => self.failed(id, seq, &e, Step::Continue),
        }
    }
}
