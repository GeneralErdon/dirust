//! `dirust history`: read-only, takes no lock.

use std::fmt::Write as _;

use dirust_core::journal::Journal;
use dirust_core::paths::AppDirs;
use serde_json::json;

use crate::exit::ExitStatus;
use crate::output::{CliError, Success, format_utc};

pub fn run(limit: usize) -> Result<Success, CliError> {
    let dirs = AppDirs::discover()?;
    let operations = match Journal::open_read_only(&dirs.journal_path())? {
        Some(journal) => journal.list_operations(limit)?,
        None => Vec::new(),
    };
    let mut human = String::new();
    if operations.is_empty() {
        human.push_str("no operations yet\n");
    }
    for op in &operations {
        let undone = op
            .undone_by
            .map(|by| format!(" (undone by #{})", by.0))
            .unwrap_or_default();
        let target = op
            .undo_of
            .map(|of| format!(" of #{}", of.0))
            .unwrap_or_default();
        let _ = writeln!(
            human,
            "#{:<5} {}  {}{target}  {}  {} action(s){undone}",
            op.id.0,
            format_utc(op.created_at_ns),
            op.kind.as_str(),
            op.status.as_str(),
            op.action_count,
        );
    }
    Ok(Success {
        data: json!({ "operations": operations }),
        human,
        exit: ExitStatus::Success,
    })
}
