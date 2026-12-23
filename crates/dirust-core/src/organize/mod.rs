//! `organize`: scan a folder, apply a template, build a plan.

use std::collections::BTreeMap;
use std::io;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;

use crate::classify::Category;
use crate::fsops::FileSystem;
use crate::names::FolderLanguage;
use crate::paths::ProtectedPaths;
use crate::plan::Plan;
use crate::template::Template;

pub mod assign;
pub mod date;
pub(crate) mod planner;
pub mod report;
pub mod scan;

use date::{DateSource, effective_date};
use report::PlanReport;
use scan::ScannedFile;

/// What to organize and how.
#[derive(Debug, Clone)]
pub struct OrganizeRequest {
    /// Folder to organize (resolved by the planner).
    pub source: PathBuf,
    /// Where files go; must exist.
    pub dest: PathBuf,
    /// The template to apply.
    pub template: Template,
    /// Name or path of the template, for the report.
    pub template_label: String,
    /// Template variables, already resolved.
    pub vars: BTreeMap<String, String>,
    /// Walk subfolders.
    pub recursive: bool,
    /// Include hidden entries.
    pub include_hidden: bool,
    /// Entry-name globs never scanned.
    pub exclude: Vec<String>,
    /// Files modified more recently are `in_use`.
    pub min_age: Duration,
    /// Language of rendered folder names.
    pub lang: FolderLanguage,
    /// Paths never touched.
    pub protected: ProtectedPaths,
    /// Files placed by hand (`--assign`), checked against the scan.
    pub assignments: Option<assign::Assignments>,
    /// Per-entry problems [`assign::Assignments::parse`] found; reported
    /// together with the key problems the planner finds.
    pub assignment_issues: Vec<assign::AssignIssue>,
    /// Files placed by hand earlier (from the journal); skipped as
    /// `hand_placed` while unchanged.
    pub pins: crate::pins::Pins,
    /// Treat hand-placed files like any other file.
    pub include_hand_placed: bool,
}

/// Why no plan could be built.
#[derive(thiserror::Error, Debug)]
pub enum OrganizeError {
    /// The source folder does not exist.
    #[error("source not found: {}", .0.display())]
    SourceNotFound(PathBuf),
    /// The source is not a folder.
    #[error("source is not a directory: {}", .0.display())]
    SourceNotADirectory(PathBuf),
    /// The destination does not exist or is not a folder.
    #[error("destination does not exist or is not a directory: {}", .0.display())]
    DestNotFound(PathBuf),
    /// The source is protected (a system folder, dirust's own data…).
    #[error("the folder is protected and is never organized: {}", .0.display())]
    ProtectedRoot(PathBuf),
    /// The source is itself a project or repository.
    #[error("the folder is a project (contains `{marker}`); organizing it would break it")]
    RootIsProject {
        /// The marker found.
        marker: String,
    },
    /// The source lies inside a project, a repository or an app bundle.
    #[error("the folder is inside the project {} (`{marker}`); organizing it would break it", project.display())]
    InsideProject {
        /// The project's own folder.
        project: PathBuf,
        /// The marker found in it, or the bundle's name.
        marker: String,
    },
    /// An exclude glob does not compile.
    #[error("invalid exclude glob `{glob}`: {reason}")]
    InvalidExclude {
        /// The glob.
        glob: String,
        /// Why.
        reason: String,
    },
    /// The assignment file has problems; nothing was planned.
    #[error("the assignments file has {} problem(s)", .0.len())]
    InvalidAssignments(Vec<assign::AssignIssue>),
    /// Reading the source failed.
    #[error("cannot read {}: {source}", path.display())]
    Io {
        /// The path.
        path: PathBuf,
        /// The cause.
        source: io::Error,
    },
}

/// Gives a file's effective date; injectable for tests.
pub type DateFn<'a> = dyn Fn(&ScannedFile, Category) -> Option<(Date, DateSource)> + Sync + 'a;

/// Build the organize plan with the real clock, time zone and metadata.
pub fn organize_plan(
    req: &OrganizeRequest,
    fs: &dyn FileSystem,
) -> Result<(Plan, PlanReport), OrganizeError> {
    let tz = TimeZone::system();
    let now = Timestamp::now();
    let dates = |file: &ScannedFile, category: Category| effective_date(file, category, &tz, now);
    organize_plan_with(req, fs, SystemTime::now(), &dates)
}

/// Build the organize plan with an explicit clock and date source.
pub fn organize_plan_with(
    req: &OrganizeRequest,
    fs: &dyn FileSystem,
    now: SystemTime,
    dates: &DateFn<'_>,
) -> Result<(Plan, PlanReport), OrganizeError> {
    planner::plan(req, fs, now, dates)
}
