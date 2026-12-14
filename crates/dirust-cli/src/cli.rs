//! Command-line definitions.

use std::path::PathBuf;

use clap::{ArgAction, Parser, Subcommand};

/// Organize and clean directories safely: every change is planned, approved,
/// journaled and can be undone.
#[derive(Parser, Debug)]
#[command(name = "dirust", version, about)]
pub struct Cli {
    /// Print exactly one JSON document on stdout (for scripts and AI agents).
    #[arg(long, global = true)]
    pub json: bool,
    /// Only print errors.
    #[arg(long, global = true)]
    pub quiet: bool,
    /// Disable colors.
    #[arg(long, global = true)]
    pub no_color: bool,
    /// More detail on stderr (repeatable).
    #[arg(short, long, action = ArgAction::Count, global = true)]
    pub verbose: u8,
    /// Never prompt; anything that needs approval fails with exit code 3.
    #[arg(long, global = true)]
    pub no_input: bool,
    #[command(subcommand)]
    pub command: Command,
}

/// Subcommands.
#[derive(Subcommand, Debug)]
pub enum Command {
    /// Apply a plan file (re-validated before anything changes).
    Apply {
        /// Plan JSON written by `--plan-out`.
        plan: PathBuf,
        /// Approve non-destructive plans without asking.
        #[arg(long)]
        yes: bool,
    },
    /// List journaled operations, newest first.
    History {
        /// Maximum number of operations to list.
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Revert the last operation, or the one with this id.
    Undo {
        /// Operation id (see `dirust history`).
        id: Option<i64>,
        /// Show the undo plan without changing anything.
        #[arg(long)]
        dry_run: bool,
        /// Write the undo plan to FILE instead of applying it.
        #[arg(long, value_name = "FILE")]
        plan_out: Option<PathBuf>,
        /// Approve without asking.
        #[arg(long)]
        yes: bool,
    },
}

impl Command {
    /// Name used in the JSON envelope.
    pub fn name(&self) -> &'static str {
        match self {
            Command::Apply { .. } => "apply",
            Command::History { .. } => "history",
            Command::Undo { .. } => "undo",
        }
    }
}

/// Subcommand names, to label usage errors.
pub const COMMAND_NAMES: &[&str] = &["apply", "history", "undo"];
