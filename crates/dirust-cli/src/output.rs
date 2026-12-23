//! Rendering: human text or the `--json` envelope, and stable error codes.

use std::fmt::{Display, Write as _};
use std::io::{self, Write};
use std::path::Path;

use dirust_core::config::ConfigError;
use dirust_core::execute::ApplyError;
use dirust_core::execute::validate::ValidationError;
use dirust_core::journal::JournalError;
use dirust_core::journal::reconcile::Reconciled;
use dirust_core::organize::OrganizeError;
use dirust_core::pathcodec::path_to_json;
use dirust_core::paths::PathsError;
use dirust_core::plan::{Action, Plan, PlanError};
use dirust_core::session::SessionError;
use dirust_core::template::{TemplateError, VarError};
use dirust_core::undo::UndoError;
use serde_json::{Value, json};

use crate::exit::ExitStatus;

/// Stable error codes for `--json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorCode {
    UsageError,
    InvalidPlan,
    PlanRejected,
    StalePlan,
    ConfirmationRequired,
    JournalUnavailable,
    JournalTooNew,
    ApplyLocked,
    NothingToUndo,
    NotFound,
    AlreadyUndone,
    IsUndo,
    IoError,
    ConfigInvalid,
    TemplateNotFound,
    TemplateInvalid,
    MissingVariable,
    UnknownVariable,
    PlanOutExists,
    DestNotFound,
    RootIsProject,
    AlreadyExists,
    InvalidAssignments,
}

impl ErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorCode::UsageError => "usage_error",
            ErrorCode::InvalidPlan => "invalid_plan",
            ErrorCode::PlanRejected => "plan_rejected",
            ErrorCode::StalePlan => "stale_plan",
            ErrorCode::ConfirmationRequired => "confirmation_required",
            ErrorCode::JournalUnavailable => "journal_unavailable",
            ErrorCode::JournalTooNew => "journal_too_new",
            ErrorCode::ApplyLocked => "apply_locked",
            ErrorCode::NothingToUndo => "nothing_to_undo",
            ErrorCode::NotFound => "not_found",
            ErrorCode::AlreadyUndone => "already_undone",
            ErrorCode::IsUndo => "is_undo",
            ErrorCode::IoError => "io_error",
            ErrorCode::ConfigInvalid => "config_invalid",
            ErrorCode::TemplateNotFound => "template_not_found",
            ErrorCode::TemplateInvalid => "template_invalid",
            ErrorCode::MissingVariable => "missing_variable",
            ErrorCode::UnknownVariable => "unknown_variable",
            ErrorCode::PlanOutExists => "plan_out_exists",
            ErrorCode::DestNotFound => "dest_not_found",
            ErrorCode::RootIsProject => "root_is_project",
            ErrorCode::AlreadyExists => "already_exists",
            ErrorCode::InvalidAssignments => "invalid_assignments",
        }
    }
}

/// A failed command.
#[derive(Debug)]
pub struct CliError {
    pub code: ErrorCode,
    pub message: String,
    pub details: Value,
}

impl CliError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> CliError {
        CliError {
            code,
            message: message.into(),
            details: json!({}),
        }
    }

    /// Add the actions recovered when the session opened, if any, so an
    /// agent learns about the recovery even when the command then fails.
    pub fn with_reconciled(mut self, reconciled: &[Reconciled]) -> CliError {
        if reconciled.is_empty() {
            return self;
        }
        let value = serde_json::to_value(reconciled).unwrap_or(Value::Null);
        match &mut self.details {
            Value::Object(map) => {
                map.insert("reconciled".to_owned(), value);
            }
            other => *other = json!({ "reconciled": value }),
        }
        self
    }

    pub fn with_details(mut self, details: Value) -> CliError {
        self.details = details;
        self
    }

    pub fn io(context: &str, path: &Path, err: &io::Error) -> CliError {
        CliError::new(
            ErrorCode::IoError,
            format!("{context} {}: {err}", path.display()),
        )
        .with_details(json!({ "path": path_to_json(path) }))
    }

    pub fn exit(&self) -> ExitStatus {
        match self.code {
            ErrorCode::UsageError
            | ErrorCode::MissingVariable
            | ErrorCode::UnknownVariable
            | ErrorCode::InvalidAssignments => ExitStatus::Usage,
            ErrorCode::ConfirmationRequired => ExitStatus::ConfirmationRequired,
            ErrorCode::InvalidPlan
            | ErrorCode::PlanRejected
            | ErrorCode::StalePlan
            | ErrorCode::JournalUnavailable
            | ErrorCode::JournalTooNew
            | ErrorCode::ApplyLocked
            | ErrorCode::NothingToUndo
            | ErrorCode::NotFound
            | ErrorCode::AlreadyUndone
            | ErrorCode::IsUndo
            | ErrorCode::IoError
            | ErrorCode::ConfigInvalid
            | ErrorCode::TemplateNotFound
            | ErrorCode::TemplateInvalid
            | ErrorCode::PlanOutExists
            | ErrorCode::DestNotFound
            | ErrorCode::RootIsProject
            | ErrorCode::AlreadyExists => ExitStatus::Error,
        }
    }
}

impl From<PlanError> for CliError {
    fn from(e: PlanError) -> CliError {
        match e {
            PlanError::Json(_) | PlanError::UnsupportedVersion(_) => {
                CliError::new(ErrorCode::InvalidPlan, e.to_string())
            }
        }
    }
}

impl From<ValidationError> for CliError {
    fn from(e: ValidationError) -> CliError {
        let code = match e {
            ValidationError::Journal(_) => ErrorCode::JournalUnavailable,
            ValidationError::UnsupportedVersion(_)
            | ValidationError::MissingRoot
            | ValidationError::MissingDest
            | ValidationError::NotAbsolute { .. }
            | ValidationError::NotNormalized { .. }
            | ValidationError::Protected { .. }
            | ValidationError::OutsideRoot { .. }
            | ValidationError::OutsideDest { .. }
            | ValidationError::SelfMove { .. }
            | ValidationError::DuplicateSource { .. }
            | ValidationError::DuplicateTarget { .. }
            | ValidationError::ActionNotAllowed { .. }
            | ValidationError::UndoTargetMissing
            | ValidationError::AlreadyUndone
            | ValidationError::UndoOfUndo
            | ValidationError::UnexpectedUndoOf
            | ValidationError::NotAnInverse { .. }
            | ValidationError::InTempDir { .. }
            | ValidationError::Unresolvable { .. } => ErrorCode::PlanRejected,
        };
        let details = json!({
            "seq": e.seq(),
            "path": e.path().map(path_to_json),
            "reason": e.reason(),
        });
        CliError::new(code, e.to_string()).with_details(details)
    }
}

impl From<JournalError> for CliError {
    fn from(e: JournalError) -> CliError {
        let code = match e {
            JournalError::TooNew(_) => ErrorCode::JournalTooNew,
            JournalError::Unavailable(_) | JournalError::Sql(_) | JournalError::Codec(_) => {
                ErrorCode::JournalUnavailable
            }
        };
        CliError::new(code, e.to_string())
    }
}

impl From<SessionError> for CliError {
    fn from(e: SessionError) -> CliError {
        match e {
            SessionError::Locked => CliError::new(ErrorCode::ApplyLocked, e.to_string()),
            SessionError::Journal(j) => j.into(),
        }
    }
}

impl From<ApplyError> for CliError {
    fn from(e: ApplyError) -> CliError {
        match e {
            ApplyError::Invalid(v) => v.into(),
            ApplyError::StalePlan { ref path } => {
                CliError::new(ErrorCode::StalePlan, e.to_string())
                    .with_details(json!({ "path": path_to_json(path) }))
            }
            ApplyError::Journal(j) => j.into(),
        }
    }
}

impl From<UndoError> for CliError {
    fn from(e: UndoError) -> CliError {
        match e {
            UndoError::NothingToUndo => CliError::new(ErrorCode::NothingToUndo, e.to_string()),
            UndoError::NotFound(id) => CliError::new(ErrorCode::NotFound, e.to_string())
                .with_details(json!({ "operation": id })),
            UndoError::AlreadyUndone(id) => CliError::new(ErrorCode::AlreadyUndone, e.to_string())
                .with_details(json!({ "operation": id })),
            UndoError::IsUndo(id) => CliError::new(ErrorCode::IsUndo, e.to_string())
                .with_details(json!({ "operation": id })),
            UndoError::Journal(j) => j.into(),
        }
    }
}

impl From<PathsError> for CliError {
    fn from(e: PathsError) -> CliError {
        match e {
            PathsError::NotAbsolute(_) | PathsError::NotNormalized(_) | PathsError::NoHome => {
                CliError::new(ErrorCode::IoError, e.to_string())
            }
        }
    }
}

impl From<ConfigError> for CliError {
    fn from(e: ConfigError) -> CliError {
        let details = match e.key() {
            Some(key) => json!({ "key": key }),
            None => json!({}),
        };
        CliError::new(ErrorCode::ConfigInvalid, e.to_string()).with_details(details)
    }
}

impl From<TemplateError> for CliError {
    fn from(e: TemplateError) -> CliError {
        let message = e.to_string();
        match e {
            TemplateError::NotFound { available, .. } => {
                CliError::new(ErrorCode::TemplateNotFound, message)
                    .with_details(json!({ "available": available }))
            }
            TemplateError::Invalid(issues) => {
                let first = issues
                    .iter()
                    .find(|i| i.severity == dirust_core::template::Severity::Error)
                    .map(|i| format!(": {} at {}", i.message, i.location))
                    .unwrap_or_default();
                CliError::new(ErrorCode::TemplateInvalid, format!("{message}{first}"))
                    .with_details(json!({ "issues": issues }))
            }
            TemplateError::InvalidName(_) => CliError::new(ErrorCode::UsageError, message),
            TemplateError::Exists(path) => CliError::new(ErrorCode::AlreadyExists, message)
                .with_details(json!({ "path": path_to_json(&path) })),
            TemplateError::Io { path, .. } => CliError::new(ErrorCode::IoError, message)
                .with_details(json!({ "path": path_to_json(&path) })),
        }
    }
}

impl From<VarError> for CliError {
    fn from(e: VarError) -> CliError {
        let message = e.to_string();
        match e {
            VarError::Missing(vars) => {
                let variables: Vec<Value> = vars
                    .iter()
                    .map(|v| json!({ "name": v.name, "prompt": v.prompt }))
                    .collect();
                CliError::new(
                    ErrorCode::MissingVariable,
                    format!("{message} (pass --set NAME=VALUE)"),
                )
                .with_details(json!({ "variables": variables }))
            }
            VarError::Unknown(name) => CliError::new(ErrorCode::UnknownVariable, message)
                .with_details(json!({ "variable": name })),
        }
    }
}

impl From<OrganizeError> for CliError {
    fn from(e: OrganizeError) -> CliError {
        let message = e.to_string();
        match e {
            OrganizeError::SourceNotFound(path) | OrganizeError::SourceNotADirectory(path) => {
                CliError::new(ErrorCode::NotFound, message)
                    .with_details(json!({ "path": path_to_json(&path) }))
            }
            OrganizeError::DestNotFound(path) => CliError::new(ErrorCode::DestNotFound, message)
                .with_details(json!({ "path": path_to_json(&path) })),
            OrganizeError::RootIsProject { marker } => {
                CliError::new(ErrorCode::RootIsProject, message)
                    .with_details(json!({ "marker": marker }))
            }
            OrganizeError::InsideProject { project, marker } => {
                CliError::new(ErrorCode::RootIsProject, message)
                    .with_details(json!({ "marker": marker, "project": path_to_json(&project) }))
            }
            OrganizeError::InvalidExclude { glob, .. } => {
                CliError::new(ErrorCode::UsageError, message).with_details(json!({ "glob": glob }))
            }
            OrganizeError::Io { path, .. } => CliError::new(ErrorCode::IoError, message)
                .with_details(json!({ "path": path_to_json(&path) })),
            OrganizeError::ProtectedRoot(path) => CliError::new(ErrorCode::PlanRejected, message)
                .with_details(json!({ "path": path_to_json(&path), "reason": "protected" })),
            OrganizeError::InvalidAssignments(issues) => {
                CliError::new(ErrorCode::InvalidAssignments, message)
                    .with_details(json!({ "issues": issues }))
            }
        }
    }
}

/// A successful command: JSON data, human text and the exit status.
#[derive(Debug)]
pub struct Success {
    pub data: Value,
    pub human: String,
    pub exit: ExitStatus,
}

/// Print the outcome (one JSON document, or human text) and return the exit status.
pub fn emit(
    json_mode: bool,
    quiet: bool,
    command: &str,
    result: Result<Success, CliError>,
) -> ExitStatus {
    match result {
        Ok(success) => {
            if json_mode {
                print_json(&json!({ "ok": true, "command": command, "data": success.data }));
            } else if !quiet && !success.human.is_empty() {
                print_stdout(&printable(&success.human));
            }
            success.exit
        }
        Err(err) => {
            if json_mode {
                print_json(&json!({
                    "ok": false,
                    "command": command,
                    "error": { "code": err.code.as_str(), "message": err.message, "details": err.details },
                }));
            } else {
                print_stderr(&printable(&human_error(&err)));
                if err.code == ErrorCode::ConfirmationRequired {
                    print_stderr(
                        "hint: run it in a terminal to be asked, or pass --yes to approve\n",
                    );
                    if let Some(plan) = err.details.get("plan_file").and_then(Value::as_str) {
                        print_stderr(&format!(
                            "saved plan: {plan} (apply it with `dirust apply {plan} --yes`)\n"
                        ));
                    }
                }
            }
            err.exit()
        }
    }
}

/// Write to stderr, ignoring failures (a closed pipe must not panic or
/// change the exit code).
pub fn print_stderr(text: &str) {
    let _ = io::stderr().lock().write_all(text.as_bytes());
}

fn print_json(value: &Value) {
    let mut text = value.to_string();
    text.push('\n');
    print_stdout(&text);
}

fn print_stdout(text: &str) {
    let mut out = io::stdout().lock();
    // A closed pipe (e.g. `| head`) is not an error worth reporting.
    let _ = out.write_all(text.as_bytes()).and_then(|()| out.flush());
}

/// `11 B`, `1.5 KiB`, `3.2 GiB`.
pub fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

/// Above this many actions, the human view shows counts instead of a list.
const LIST_LIMIT: usize = 50;

/// Whole output with control characters replaced, so nothing in it can send
/// escape sequences to the terminal. Tabs and line breaks stay; a carriage
/// return only before a line feed, since alone it overwrites the line.
pub fn printable(text: &str) -> String {
    let mut chars = text.chars().peekable();
    let mut out = String::with_capacity(text.len());
    while let Some(c) = chars.next() {
        let keep = match c {
            '\n' | '\t' => true,
            '\r' => chars.peek() == Some(&'\n'),
            c => !c.is_control(),
        };
        out.push(if keep { c } else { '\u{fffd}' });
    }
    out
}

/// A path or name inside human text: every control character replaced, line
/// breaks included, so it cannot fake a line of the output. So are the
/// characters that reverse the text direction (`exe.jpg` for `gpj.exe`).
pub fn one_line(name: impl Display) -> String {
    name.to_string()
        .chars()
        .map(|c| match c {
            '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => '\u{fffd}',
            c if c.is_control() => '\u{fffd}',
            c => c,
        })
        .collect()
}

/// Most problems of an assignment file printed for people.
const MAX_ISSUES: usize = 50;

/// An error for people: the message, then every assignment problem.
fn human_error(err: &CliError) -> String {
    let mut out = format!("error: {}\n", err.message);
    if !matches!(err.code, ErrorCode::InvalidAssignments) {
        return out;
    }
    let issues = err.details["issues"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    for issue in issues.iter().take(MAX_ISSUES) {
        let text = |key: &str| one_line(issue[key].as_str().unwrap_or_default());
        let _ = match issue["key"].as_str() {
            Some(key) => writeln!(
                out,
                "  {} `{}`: {}",
                text("code"),
                one_line(key),
                text("message")
            ),
            None => writeln!(out, "  {}: {}", text("code"), text("message")),
        };
    }
    if issues.len() > MAX_ISSUES {
        let _ = writeln!(out, "  … and {} more", issues.len() - MAX_ISSUES);
    }
    out
}

/// Human description of a plan (stderr for prompts, stdout for dry runs).
pub fn human_plan(plan: &Plan) -> String {
    let s = plan.summary();
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{} action(s): {} folder(s) to create, {} file(s) to move ({}), {} empty folder(s) to remove",
        plan.actions.len(),
        s.create_dirs,
        s.moves,
        human_bytes(s.bytes_moved),
        s.remove_dirs
    );
    if plan.actions.len() <= LIST_LIMIT {
        for action in &plan.actions {
            let _ = writeln!(out, "  {}", describe(action));
        }
    } else {
        let _ = writeln!(out, "  (too many to list)");
    }
    out
}

/// One-line description of an action.
pub fn describe(action: &Action) -> String {
    match action {
        Action::CreateDir { path } => format!("create folder {}", one_line(path.display())),
        Action::Move { from, to, .. } => format!(
            "move {} -> {}",
            one_line(from.display()),
            one_line(to.display())
        ),
        Action::RemoveEmptyDir { path } => {
            format!("remove empty folder {}", one_line(path.display()))
        }
        Action::Pin { path, .. } => format!("keep {} (placed by hand)", one_line(path.display())),
        _ => "unknown action".to_owned(),
    }
}

/// `YYYY-MM-DD HH:MM:SS UTC` from nanoseconds since the Unix epoch.
pub fn format_utc(ns: i64) -> String {
    let secs = ns.div_euclid(1_000_000_000);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02} UTC",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_dates_and_sizes() {
        assert_eq!(format_utc(0), "1970-01-01 00:00:00 UTC");
        assert_eq!(
            format_utc(1_700_000_000_000_000_000),
            "2023-11-14 22:13:20 UTC"
        );
        assert_eq!(format_utc(-1_000_000_000), "1969-12-31 23:59:59 UTC");
        assert_eq!(human_bytes(11), "11 B");
        assert_eq!(human_bytes(1536), "1.5 KiB");
    }
}
