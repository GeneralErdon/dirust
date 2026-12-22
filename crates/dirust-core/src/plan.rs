//! The plan model: a pure, serializable list of actions that `apply` executes.

use std::ffi::OsString;
use std::io;
use std::path::PathBuf;
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};

/// Version of the plan JSON format written and accepted by this build.
pub const PLAN_FORMAT_VERSION: u32 = 1;

/// Prefix of the hidden temporary files used for verified cross-device moves.
pub const TEMP_PREFIX: &str = ".dirust-tmp-";

/// Deterministic temp file name for action `seq` of operation `op`.
///
/// Reconciliation after a crash removes exactly this file and nothing else.
pub fn temp_name_for(op: i64, seq: u32) -> OsString {
    OsString::from(format!("{TEMP_PREFIX}{op}-{seq}"))
}

/// Size and modification time of a file, used to detect stale plans.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct FileStamp {
    /// Size in bytes.
    pub size: u64,
    /// Modification time in nanoseconds since the Unix epoch (negative before 1970).
    pub mtime_ns: i64,
}

impl FileStamp {
    /// Build a stamp from file metadata. Errors from `modified()` propagate.
    pub fn from_metadata(meta: &std::fs::Metadata) -> io::Result<FileStamp> {
        let modified = meta.modified()?;
        let overflow =
            || io::Error::new(io::ErrorKind::InvalidData, "modification time out of range");
        let mtime_ns = match modified.duration_since(UNIX_EPOCH) {
            Ok(after) => i64::try_from(after.as_nanos()).map_err(|_| overflow())?,
            Err(before) => i64::try_from(before.duration().as_nanos())
                .map(|n| -n)
                .map_err(|_| overflow())?,
        };
        Ok(FileStamp {
            size: meta.len(),
            mtime_ns,
        })
    }
}

/// Which command produced a plan; `apply` re-validates by this kind.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum OperationKind {
    /// Files sorted into a destination by a template.
    Organize,
    /// Reversal of a journaled operation.
    Undo,
}

impl OperationKind {
    /// Stable snake_case name, as used in JSON and the journal.
    pub fn as_str(self) -> &'static str {
        match self {
            OperationKind::Organize => "organize",
            OperationKind::Undo => "undo",
        }
    }

    /// Inverse of [`OperationKind::as_str`].
    pub fn parse(name: &str) -> Option<OperationKind> {
        match name {
            "organize" => Some(OperationKind::Organize),
            "undo" => Some(OperationKind::Undo),
            _ => None,
        }
    }
}

/// One step of a plan.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
#[non_exhaustive]
pub enum Action {
    /// Create a single directory level.
    CreateDir {
        /// Directory to create.
        #[serde(with = "crate::pathcodec::serde_path")]
        path: PathBuf,
    },
    /// Move a regular file without ever replacing an existing entry.
    Move {
        /// Current location.
        #[serde(with = "crate::pathcodec::serde_path")]
        from: PathBuf,
        /// New location.
        #[serde(with = "crate::pathcodec::serde_path")]
        to: PathBuf,
        /// Expected size and mtime of `from`.
        stamp: FileStamp,
        /// Placed by hand (an assignment): the journal remembers the target
        /// so later runs leave it alone. Omitted from JSON when false.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        pinned: bool,
    },
    /// Remember a hand-placed file that already sits where it was assigned.
    /// Touches nothing on disk.
    Pin {
        /// The file.
        #[serde(with = "crate::pathcodec::serde_path")]
        path: PathBuf,
        /// Expected size and mtime.
        stamp: FileStamp,
    },
    /// Remove a directory only if it is empty.
    RemoveEmptyDir {
        /// Directory to remove.
        #[serde(with = "crate::pathcodec::serde_path")]
        path: PathBuf,
    },
}

impl Action {
    /// Whether this action needs the PIN confirmation (trash/delete).
    pub fn is_destructive(&self) -> bool {
        match self {
            Action::CreateDir { .. }
            | Action::Move { .. }
            | Action::RemoveEmptyDir { .. }
            | Action::Pin { .. } => false,
        }
    }
}

/// A complete, self-describing plan.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    /// Must equal [`PLAN_FORMAT_VERSION`].
    pub format_version: u32,
    /// The command that produced the plan.
    pub kind: OperationKind,
    /// Roots the sources must live in.
    #[serde(with = "crate::pathcodec::serde_vec_path")]
    pub roots: Vec<PathBuf>,
    /// Destination the targets must live in, when the kind has one.
    #[serde(with = "crate::pathcodec::serde_opt_path")]
    pub dest: Option<PathBuf>,
    /// For undo plans: the operation being reversed.
    pub undo_of: Option<i64>,
    /// Ordered actions.
    pub actions: Vec<Action>,
}

/// Counts shown before approval.
#[derive(Serialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PlanSummary {
    /// Number of `CreateDir` actions.
    pub create_dirs: usize,
    /// Number of `Move` actions.
    pub moves: usize,
    /// Number of `RemoveEmptyDir` actions.
    pub remove_dirs: usize,
    /// Total bytes of the files to move.
    pub bytes_moved: u64,
    /// Number of `Pin` actions (hand-placed files already in place).
    pub pins: usize,
}

/// Errors reading a plan.
#[derive(thiserror::Error, Debug)]
pub enum PlanError {
    /// Malformed JSON, wrong types, unknown actions or fields.
    #[error("invalid plan JSON: {0}")]
    Json(#[from] serde_json::Error),
    /// The plan was written by an incompatible dirust.
    #[error("unsupported plan format version {0}")]
    UnsupportedVersion(u32),
}

impl Plan {
    /// Pretty-printed JSON.
    pub fn to_json(&self) -> Result<String, PlanError> {
        Ok(serde_json::to_string_pretty(self)?)
    }

    /// Parse and check the format version.
    pub fn from_json(json: &str) -> Result<Plan, PlanError> {
        #[derive(Deserialize)]
        struct VersionProbe {
            format_version: u32,
        }
        let probe: VersionProbe = serde_json::from_str(json)?;
        if probe.format_version != PLAN_FORMAT_VERSION {
            return Err(PlanError::UnsupportedVersion(probe.format_version));
        }
        Ok(serde_json::from_str(json)?)
    }

    /// Whether the plan places files by hand (pinned moves or pins); such a
    /// plan is never auto-approved.
    pub fn has_pinned_moves(&self) -> bool {
        self.actions
            .iter()
            .any(|a| matches!(a, Action::Move { pinned: true, .. } | Action::Pin { .. }))
    }

    /// Whether any action needs the PIN confirmation.
    pub fn is_destructive(&self) -> bool {
        self.actions.iter().any(Action::is_destructive)
    }

    /// Counts and bytes for the approval prompt.
    pub fn summary(&self) -> PlanSummary {
        self.actions
            .iter()
            .fold(PlanSummary::default(), |mut s, action| {
                match action {
                    Action::CreateDir { .. } => s.create_dirs += 1,
                    Action::Move { stamp, .. } => {
                        s.moves += 1;
                        s.bytes_moved = s.bytes_moved.saturating_add(stamp.size);
                    }
                    Action::RemoveEmptyDir { .. } => s.remove_dirs += 1,
                    Action::Pin { .. } => s.pins += 1,
                }
                s
            })
    }
}
