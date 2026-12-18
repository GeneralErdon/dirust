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
    /// The target folder would be hidden, project-like, temp-like, a bundle,
    /// or inside an opaque or protected folder.
    UnsafeTarget,
    /// Placed by hand earlier (an assignment); later runs leave it alone.
    HandPlaced,
    /// An assigned file the scan never walked (hidden, excluded, temp).
    Excluded,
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
            SkipReason::UnsafeTarget => "unsafe_target",
            SkipReason::HandPlaced => "hand_placed",
            SkipReason::Excluded => "excluded",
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

/// A file the plan leaves without a place (`no_rule` or `no_date`), which
/// can be assigned by hand.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct Leftover {
    /// Absolute path.
    #[serde(with = "crate::pathcodec::serde_path")]
    pub path: PathBuf,
    /// `no_rule` or `no_date`.
    pub reason: SkipReason,
    /// The file's category.
    pub category: crate::classify::Category,
    /// Size in bytes.
    pub size: u64,
}

/// How the assignments of an `--assign` run were used. Every assigned key
/// that is not an issue counts once: `total == planned + already_placed +
/// skipped.len()`.
#[derive(Serialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct AssignReport {
    /// Assigned keys that resolved to a file (or to a skipped entry).
    pub total: usize,
    /// Files that will move.
    pub planned: usize,
    /// Files already in their assigned folder (pinned without moving).
    pub already_placed: usize,
    /// Assigned files a rule would also have matched.
    pub overrides: usize,
    /// Assigned files left in place, with why, in key order.
    pub skipped: Vec<AssignSkip>,
}

/// An assigned file that stays where it is.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct AssignSkip {
    /// The key, as written.
    pub key: String,
    /// Why it stays.
    pub reason: SkipReason,
}

/// Most example file names kept per destination folder.
pub const FOLDER_EXAMPLES: usize = 3;

/// Everything `organize` learned while planning, for previews and JSON.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct PlanReport {
    /// Template name or path.
    pub template: String,
    /// Resolved source folder.
    #[serde(with = "crate::pathcodec::serde_path")]
    pub source: PathBuf,
    /// Resolved destination folder.
    #[serde(with = "crate::pathcodec::serde_path")]
    pub dest: PathBuf,
    /// Whether subfolders were walked.
    pub recursive: bool,
    /// Language of rendered folder names.
    pub folder_language: crate::names::FolderLanguage,
    /// Files already in a folder of the right shape.
    pub already_placed: usize,
    /// Destination folders receiving files: most files first, then by path.
    pub folders: Vec<FolderSummary>,
    /// Source folders files leave (only with `-R`): most files first.
    pub sources: Vec<SourceSummary>,
    /// How each planned file got its date.
    pub date_sources: std::collections::BTreeMap<super::date::DateSource, usize>,
    /// Entries left in place, sorted by path.
    pub skipped: Vec<Skip>,
    /// Extensions of `no_rule` files (`""`: no extension).
    pub no_rule_extensions: std::collections::BTreeMap<String, usize>,
    /// Files that get a ` (n)` suffix.
    pub renamed: Vec<Renamed>,
    /// Folders removed because the plan empties them.
    #[serde(with = "crate::pathcodec::serde_vec_path")]
    pub removed_dirs: Vec<PathBuf>,
    /// Per template rule, in order: how many files the rule matched
    /// (planned, already placed or skipped afterwards).
    pub rule_counts: Vec<usize>,
    /// Files left without a place, sorted by path.
    pub leftovers: Vec<Leftover>,
    /// How assignments were used, with `--assign`.
    pub assigned: Option<AssignReport>,
}

/// One destination folder.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct FolderSummary {
    /// Relative to the destination.
    #[serde(with = "crate::pathcodec::serde_path")]
    pub path: PathBuf,
    /// Files moving in.
    pub files: usize,
    /// Their total size.
    pub bytes: u64,
    /// Whether the plan creates the folder.
    pub new: bool,
    /// From a fallback path, or a segment changed by sanitization.
    pub special: bool,
    /// The first few file names, sorted.
    pub examples: Vec<String>,
}

/// A file that gets a ` (n)` suffix.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct Renamed {
    /// Current path.
    #[serde(with = "crate::pathcodec::serde_path")]
    pub from: PathBuf,
    /// New path.
    #[serde(with = "crate::pathcodec::serde_path")]
    pub to: PathBuf,
}

/// One source folder files leave.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct SourceSummary {
    /// Relative to the source.
    #[serde(with = "crate::pathcodec::serde_path")]
    pub path: PathBuf,
    /// Files leaving it.
    pub files: usize,
}
