//! What a plan run reports: skips, renames and aggregates.

use std::path::PathBuf;

use serde::Serialize;

/// Why a file or folder was left where it is (stable snake_case codes).
#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum SkipReason {
    /// A top-level folder without `-R`.
    Directory,
    /// Symlink, FIFO, socket or device.
    NotARegularFile,
    /// Still being written (partial download, recently modified).
    InUse,
    /// A project, repository, app bundle or protected folder.
    OpaqueDir,
    /// Could not be read.
    Unreadable,
    /// No template rule matched and the fallback is `skip`.
    NoRule,
    /// No valid date for a date-based path.
    NoDate,
    /// The name is not valid UTF-8 and the path needs it.
    InvalidName,
    /// A file sits where a target folder must go.
    TargetDirBlocked,
    /// An identical file is already at the destination.
    DuplicateAtDestination,
    /// An identical file earlier in the plan goes to the same place.
    DuplicateInSource,
    /// The target name or path would be too long.
    PathTooLong,
}

impl SkipReason {
    /// Stable code.
    pub fn as_str(self) -> &'static str {
        match self {
            SkipReason::Directory => "directory",
            SkipReason::NotARegularFile => "not_a_regular_file",
            SkipReason::InUse => "in_use",
            SkipReason::OpaqueDir => "opaque_dir",
            SkipReason::Unreadable => "unreadable",
            SkipReason::NoRule => "no_rule",
            SkipReason::NoDate => "no_date",
            SkipReason::InvalidName => "invalid_name",
            SkipReason::TargetDirBlocked => "target_dir_blocked",
            SkipReason::DuplicateAtDestination => "duplicate_at_destination",
            SkipReason::DuplicateInSource => "duplicate_in_source",
            SkipReason::PathTooLong => "path_too_long",
        }
    }
}

/// One entry left in place, with why.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct Skip {
    /// Absolute path.
    #[serde(with = "crate::pathcodec::serde_path")]
    pub path: PathBuf,
    /// Why.
    pub reason: SkipReason,
}
