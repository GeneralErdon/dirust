//! `apply` never trusts the plan file: re-validate it by operation kind.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};

use crate::fsops::FileSystem;
use crate::journal::{ActionStatus, Journal, JournalError, OperationId};
use crate::paths::{
    PathsError, ProtectedPaths, check_normalized_absolute, is_strictly_within, is_within, same_path,
};
use crate::plan::{Action, OperationKind, PLAN_FORMAT_VERSION, Plan};

/// Why a plan was rejected. The whole plan is refused; nothing is applied.
#[derive(thiserror::Error, Debug, Clone, PartialEq, Eq)]
pub enum ValidationError {
    /// Format version not supported by this build.
    #[error("unsupported plan format version {0}")]
    UnsupportedVersion(u32),
    /// The kind needs exactly one root.
    #[error("plan must have exactly one root")]
    MissingRoot,
    /// The kind needs a destination.
    #[error("plan has no destination")]
    MissingDest,
    /// A path is relative.
    #[error("path is not absolute: {}", path.display())]
    NotAbsolute {
        /// Offending action, `None` for roots/dest.
        seq: Option<u32>,
        /// Offending path.
        path: PathBuf,
    },
    /// A path contains `.` or `..`.
    #[error("path is not normalized: {}", path.display())]
    NotNormalized {
        /// Offending action, `None` for roots/dest.
        seq: Option<u32>,
        /// Offending path.
        path: PathBuf,
    },
    /// A path (or what it resolves to) is protected.
    #[error("path is protected: {}", path.display())]
    Protected {
        /// Offending action, `None` for roots/dest.
        seq: Option<u32>,
        /// Offending path.
        path: PathBuf,
    },
    /// A source (or removed dir) is not inside the root.
    #[error("path is outside the root: {}", path.display())]
    OutsideRoot {
        /// Offending action.
        seq: Option<u32>,
        /// Offending path.
        path: PathBuf,
    },
    /// A target is not inside the destination.
    #[error("path is outside the destination: {}", path.display())]
    OutsideDest {
        /// Offending action.
        seq: Option<u32>,
        /// Offending path.
        path: PathBuf,
    },
    /// A move onto itself.
    #[error("action {seq} moves a file onto itself")]
    SelfMove {
        /// Offending action.
        seq: u32,
    },
    /// Two moves share a source.
    #[error("action {seq} moves a source already moved: {}", path.display())]
    DuplicateSource {
        /// Offending action.
        seq: u32,
        /// Offending path.
        path: PathBuf,
    },
    /// Two moves share a target.
    #[error("action {seq} targets a path already targeted: {}", path.display())]
    DuplicateTarget {
        /// Offending action.
        seq: u32,
        /// Offending path.
        path: PathBuf,
    },
    /// The action kind is not allowed for this operation kind.
    #[error("action {seq} is not allowed in a {} plan", kind.as_str())]
    ActionNotAllowed {
        /// Offending action.
        seq: u32,
        /// Kind of the plan.
        kind: OperationKind,
    },
    /// The undo target is missing from the plan or the journal.
    #[error("the operation to undo is not in the journal")]
    UndoTargetMissing,
    /// The undo target was already fully undone.
    #[error("the operation was already undone")]
    AlreadyUndone,
    /// Undoing an undo is not supported.
    #[error("an undo operation cannot be undone")]
    UndoOfUndo,
    /// Only undo plans may name an operation to undo.
    #[error("only an undo plan may set undo_of")]
    UnexpectedUndoOf,
    /// An undo action does not reverse a journaled action (or is out of order).
    #[error("action {seq} does not reverse the journaled operation")]
    NotAnInverse {
        /// Offending action.
        seq: u32,
    },
    /// Touches the OS temp dir while the root is elsewhere.
    #[error("path is in the temporary directory: {}", path.display())]
    InTempDir {
        /// Offending action, `None` for roots/dest.
        seq: Option<u32>,
        /// Offending path.
        path: PathBuf,
    },
    /// The real location of a path could not be determined.
    #[error("cannot resolve {}: {error}", path.display())]
    Unresolvable {
        /// Offending path.
        path: PathBuf,
        /// Underlying error.
        error: String,
    },
    /// The journal could not be read.
    #[error("cannot read the journal: {0}")]
    Journal(String),
}

impl ValidationError {
    /// Offending action, if any.
    pub fn seq(&self) -> Option<u32> {
        use ValidationError as E;
        match self {
            E::NotAbsolute { seq, .. }
            | E::NotNormalized { seq, .. }
            | E::Protected { seq, .. }
            | E::OutsideRoot { seq, .. }
            | E::OutsideDest { seq, .. }
            | E::InTempDir { seq, .. } => *seq,
            E::SelfMove { seq }
            | E::DuplicateSource { seq, .. }
            | E::DuplicateTarget { seq, .. }
            | E::ActionNotAllowed { seq, .. }
            | E::NotAnInverse { seq } => Some(*seq),
            E::UnsupportedVersion(_)
            | E::MissingRoot
            | E::MissingDest
            | E::UndoTargetMissing
            | E::AlreadyUndone
            | E::UndoOfUndo
            | E::UnexpectedUndoOf
            | E::Unresolvable { .. }
            | E::Journal(_) => None,
        }
    }

    /// Offending path, if any.
    pub fn path(&self) -> Option<&Path> {
        use ValidationError as E;
        match self {
            E::NotAbsolute { path, .. }
            | E::NotNormalized { path, .. }
            | E::Protected { path, .. }
            | E::OutsideRoot { path, .. }
            | E::OutsideDest { path, .. }
            | E::DuplicateSource { path, .. }
            | E::DuplicateTarget { path, .. }
            | E::InTempDir { path, .. }
            | E::Unresolvable { path, .. } => Some(path),
            E::UnsupportedVersion(_)
            | E::MissingRoot
            | E::MissingDest
            | E::SelfMove { .. }
            | E::ActionNotAllowed { .. }
            | E::UndoTargetMissing
            | E::AlreadyUndone
            | E::UndoOfUndo
            | E::UnexpectedUndoOf
            | E::NotAnInverse { .. }
            | E::Journal(_) => None,
        }
    }

    /// Stable snake_case reason, for `--json` details.
    pub fn reason(&self) -> &'static str {
        use ValidationError as E;
        match self {
            E::UnsupportedVersion(_) => "unsupported_version",
            E::MissingRoot => "missing_root",
            E::MissingDest => "missing_dest",
            E::NotAbsolute { .. } => "not_absolute",
            E::NotNormalized { .. } => "not_normalized",
            E::Protected { .. } => "protected",
            E::OutsideRoot { .. } => "outside_root",
            E::OutsideDest { .. } => "outside_dest",
            E::SelfMove { .. } => "self_move",
            E::DuplicateSource { .. } => "duplicate_source",
            E::DuplicateTarget { .. } => "duplicate_target",
            E::ActionNotAllowed { .. } => "action_not_allowed",
            E::UndoTargetMissing => "undo_target_missing",
            E::AlreadyUndone => "already_undone",
            E::UndoOfUndo => "undo_of_undo",
            E::UnexpectedUndoOf => "unexpected_undo_of",
            E::NotAnInverse { .. } => "not_an_inverse",
            E::InTempDir { .. } => "in_temp_dir",
            E::Unresolvable { .. } => "unresolvable",
            E::Journal(_) => "journal",
        }
    }
}

impl From<JournalError> for ValidationError {
    fn from(e: JournalError) -> Self {
        ValidationError::Journal(e.to_string())
    }
}

/// A path in both its textual and its resolved (symlink-free) form.
struct Checked {
    text: PathBuf,
    real: PathBuf,
}

impl Checked {
    fn within(&self, container: &Checked) -> bool {
        is_within(&self.text, &container.text) && is_within(&self.real, &container.real)
    }

    fn strictly_within(&self, container: &Checked) -> bool {
        self.within(container)
            && is_strictly_within(&self.text, &container.text)
            && is_strictly_within(&self.real, &container.real)
    }
}

struct Validator<'a> {
    protected: &'a ProtectedPaths,
    fs: &'a dyn FileSystem,
    /// Resolved form of directories already canonicalized.
    cache: HashMap<PathBuf, PathBuf>,
    /// Whether every root is inside the OS temp dir.
    roots_in_temp: bool,
}

fn shape_error(e: PathsError, seq: Option<u32>) -> ValidationError {
    match e {
        PathsError::NotAbsolute(path) => ValidationError::NotAbsolute { seq, path },
        PathsError::NotNormalized(path) => ValidationError::NotNormalized { seq, path },
        PathsError::NoHome => ValidationError::Unresolvable {
            path: PathBuf::new(),
            error: e.to_string(),
        },
    }
}

impl Validator<'_> {
    /// Canonicalize the nearest existing ancestor of `path` and re-append the
    /// missing tail, so symlinked directories are seen for what they are.
    fn resolve_dir(&mut self, path: &Path) -> Result<PathBuf, ValidationError> {
        if let Some(hit) = self.cache.get(path) {
            return Ok(hit.clone());
        }
        let mut existing = path;
        let mut tail = Vec::new();
        let resolved = loop {
            match self.fs.canonicalize(existing) {
                Ok(mut real) => {
                    real.extend(tail.iter().rev());
                    break real;
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    // Truly absent, or a dangling symlink whose target may
                    // appear before the move: only the former may be walked past.
                    if !matches!(self.fs.exists_no_follow(existing), Ok(false)) {
                        return Err(unresolvable(path, &e));
                    }
                    match (existing.file_name(), existing.parent()) {
                        (Some(name), Some(parent)) => {
                            tail.push(name);
                            existing = parent;
                        }
                        _ => return Err(unresolvable(path, &e)),
                    }
                }
                Err(e) => return Err(unresolvable(path, &e)),
            }
        };
        self.cache.insert(path.to_path_buf(), resolved.clone());
        Ok(resolved)
    }

    /// Resolve the parent chain but keep the last component literal: the
    /// executor itself refuses to follow a symlink at the final component.
    fn resolve_entry(&mut self, path: &Path) -> Result<PathBuf, ValidationError> {
        match (path.parent(), path.file_name()) {
            (Some(parent), Some(name)) => Ok(self.resolve_dir(parent)?.join(name)),
            _ => self.resolve_dir(path),
        }
    }

    fn in_temp(&self, p: &Checked) -> bool {
        is_within(&p.text, self.protected.temp_dir())
            || is_within(&p.real, self.protected.temp_dir())
            || is_within(&p.text, &std::env::temp_dir())
    }

    /// Root or destination: shape, container protection, resolved form.
    fn container(&mut self, path: &Path) -> Result<Checked, ValidationError> {
        check_normalized_absolute(path).map_err(|e| shape_error(e, None))?;
        let real = self.resolve_dir(path)?;
        for p in [path, real.as_path()] {
            if self.protected.is_protected_container(p) {
                return Err(ValidationError::Protected {
                    seq: None,
                    path: p.to_path_buf(),
                });
            }
        }
        Ok(Checked {
            text: path.to_path_buf(),
            real,
        })
    }

    /// A path an action touches: shape, protection (textual and resolved), temp rule.
    fn entry(&mut self, seq: u32, path: &Path) -> Result<Checked, ValidationError> {
        check_normalized_absolute(path).map_err(|e| shape_error(e, Some(seq)))?;
        let real = self.resolve_entry(path)?;
        for p in [path, real.as_path()] {
            if self.protected.is_protected(p) {
                return Err(ValidationError::Protected {
                    seq: Some(seq),
                    path: p.to_path_buf(),
                });
            }
        }
        let checked = Checked {
            text: path.to_path_buf(),
            real,
        };
        self.temp_rule(Some(seq), &checked)?;
        Ok(checked)
    }

    fn temp_rule(&self, seq: Option<u32>, p: &Checked) -> Result<(), ValidationError> {
        if !self.roots_in_temp && self.in_temp(p) {
            return Err(ValidationError::InTempDir {
                seq,
                path: p.text.clone(),
            });
        }
        Ok(())
    }
}

fn unresolvable(path: &Path, e: &io::Error) -> ValidationError {
    ValidationError::Unresolvable {
        path: path.to_path_buf(),
        error: e.to_string(),
    }
}

/// Case-folded key for duplicate detection (case-insensitive platforms).
fn dup_key(path: &Path) -> PathBuf {
    if cfg!(any(windows, target_os = "macos")) {
        PathBuf::from(path.to_string_lossy().to_lowercase())
    } else {
        path.to_path_buf()
    }
}

/// Re-validate `plan` against the rules of its operation kind (spec §5.4).
pub fn validate(
    plan: &Plan,
    protected: &ProtectedPaths,
    journal: &Journal,
    fs: &dyn FileSystem,
) -> Result<(), ValidationError> {
    if plan.format_version != PLAN_FORMAT_VERSION {
        return Err(ValidationError::UnsupportedVersion(plan.format_version));
    }
    let mut v = Validator {
        protected,
        fs,
        cache: HashMap::new(),
        roots_in_temp: false,
    };
    match plan.kind {
        OperationKind::Organize => validate_organize(plan, &mut v),
        OperationKind::Undo => validate_undo(plan, journal, &mut v),
    }
}

fn validate_organize(plan: &Plan, v: &mut Validator<'_>) -> Result<(), ValidationError> {
    if plan.undo_of.is_some() {
        return Err(ValidationError::UnexpectedUndoOf);
    }
    let [root] = plan.roots.as_slice() else {
        return Err(ValidationError::MissingRoot);
    };
    let dest = plan.dest.as_deref().ok_or(ValidationError::MissingDest)?;
    let root = v.container(root)?;
    let dest = v.container(dest)?;
    v.roots_in_temp = v.in_temp(&root);
    v.temp_rule(None, &dest)?;

    let mut sources = HashSet::new();
    let mut targets = HashSet::new();
    for (index, action) in plan.actions.iter().enumerate() {
        let seq = u32::try_from(index).unwrap_or(u32::MAX);
        match action {
            Action::CreateDir { path } => {
                let p = v.entry(seq, path)?;
                if !p.within(&dest) {
                    return Err(ValidationError::OutsideDest {
                        seq: Some(seq),
                        path: path.clone(),
                    });
                }
            }
            Action::Move { from, to, .. } => {
                let f = v.entry(seq, from)?;
                let t = v.entry(seq, to)?;
                if !f.within(&root) {
                    return Err(ValidationError::OutsideRoot {
                        seq: Some(seq),
                        path: from.clone(),
                    });
                }
                if !t.within(&dest) {
                    return Err(ValidationError::OutsideDest {
                        seq: Some(seq),
                        path: to.clone(),
                    });
                }
                if same_path(&f.text, &t.text) || same_path(&f.real, &t.real) {
                    return Err(ValidationError::SelfMove { seq });
                }
                if !sources.insert(dup_key(&f.real)) {
                    return Err(ValidationError::DuplicateSource {
                        seq,
                        path: from.clone(),
                    });
                }
                if !targets.insert(dup_key(&t.real)) {
                    return Err(ValidationError::DuplicateTarget {
                        seq,
                        path: to.clone(),
                    });
                }
            }
            Action::RemoveEmptyDir { path } => {
                let p = v.entry(seq, path)?;
                if !p.strictly_within(&root) {
                    return Err(ValidationError::OutsideRoot {
                        seq: Some(seq),
                        path: path.clone(),
                    });
                }
            }
            Action::Pin { path, .. } => {
                let p = v.entry(seq, path)?;
                if !p.within(&root) {
                    return Err(ValidationError::OutsideRoot {
                        seq: Some(seq),
                        path: path.clone(),
                    });
                }
                if !p.within(&dest) {
                    return Err(ValidationError::OutsideDest {
                        seq: Some(seq),
                        path: path.clone(),
                    });
                }
                if !sources.insert(dup_key(&p.real)) {
                    return Err(ValidationError::DuplicateSource {
                        seq,
                        path: path.clone(),
                    });
                }
            }
        }
    }
    Ok(())
}

/// Inverse of a journaled `done` action (moves use the after-stamp). Undo
/// never pins: a `Pin` has no inverse (undo deletes the operation's pins)
/// and reversed moves are not pinned.
fn inverse(action: &Action, after: Option<crate::plan::FileStamp>) -> Option<Action> {
    match action {
        Action::CreateDir { path } => Some(Action::RemoveEmptyDir { path: path.clone() }),
        Action::RemoveEmptyDir { path } => Some(Action::CreateDir { path: path.clone() }),
        Action::Move { from, to, .. } => after.map(|stamp| Action::Move {
            from: to.clone(),
            to: from.clone(),
            stamp,
            pinned: false,
        }),
        Action::Pin { .. } => None,
    }
}

/// Expected undo actions for `target`, in application order: inverses of its
/// `done` actions not yet reversed, newest first.
pub(crate) fn expected_undo_actions(
    journal: &Journal,
    target: OperationId,
) -> Result<Vec<Action>, JournalError> {
    let reversed = journal.reversed_actions(target)?;
    let mut done: Vec<_> = journal
        .actions(target)?
        .into_iter()
        .filter(|r| r.status == ActionStatus::Done && !reversed.contains(&r.id))
        .collect();
    done.sort_by_key(|r| std::cmp::Reverse(r.seq));
    Ok(done
        .iter()
        .filter_map(|r| inverse(&r.action, r.after))
        .collect())
}

/// Whether undoing `target`, not yet marked undone, still has something to
/// do when no action needs reversing: it placed files by hand, and marking
/// it undone forgets that (spec §9.1).
pub(crate) fn has_pins_to_release(
    journal: &Journal,
    target: OperationId,
) -> Result<bool, JournalError> {
    Ok(journal
        .actions(target)?
        .iter()
        .any(|r| r.status == ActionStatus::Done && matches!(r.action, Action::Pin { .. })))
}

fn validate_undo(
    plan: &Plan,
    journal: &Journal,
    v: &mut Validator<'_>,
) -> Result<(), ValidationError> {
    let target = OperationId(plan.undo_of.ok_or(ValidationError::UndoTargetMissing)?);
    let record = journal
        .operation(target)?
        .ok_or(ValidationError::UndoTargetMissing)?;
    if record.kind == OperationKind::Undo {
        return Err(ValidationError::UndoOfUndo);
    }
    if record.undone_by.is_some() {
        return Err(ValidationError::AlreadyUndone);
    }
    let expected = expected_undo_actions(journal, target)?;
    if expected.is_empty() && !has_pins_to_release(journal, target)? {
        return Err(ValidationError::AlreadyUndone);
    }

    for root in &plan.roots {
        v.container(root)?;
    }
    // The temp rule follows the journaled operation, not the undo plan's own
    // roots: if the original was allowed to take files out of the temp dir,
    // its undo must be allowed to put them back.
    let mut roots_in_temp = !record.roots.is_empty();
    for root in &record.roots {
        let root = v.container(root)?;
        roots_in_temp &= v.in_temp(&root);
    }
    v.roots_in_temp = roots_in_temp;

    // Subsequence match: same relative order, items may be dropped.
    let mut remaining = expected.iter();
    for (index, action) in plan.actions.iter().enumerate() {
        let seq = u32::try_from(index).unwrap_or(u32::MAX);
        if !remaining.any(|e| e == action) {
            return Err(ValidationError::NotAnInverse { seq });
        }
        match action {
            Action::CreateDir { path } | Action::RemoveEmptyDir { path } => {
                v.entry(seq, path)?;
            }
            Action::Move { from, to, .. } => {
                v.entry(seq, from)?;
                v.entry(seq, to)?;
            }
            Action::Pin { .. } => return Err(ValidationError::NotAnInverse { seq }),
        }
    }
    Ok(())
}
