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

const ORGANIZE_HELP: &str = "\
Examples:
  dirust organize ~/Downloads                 preview, then ask y/N
  dirust organize ~/Downloads -t by-date -R   by year/month, subfolders too
  dirust organize ~/Pictures -t photos-trip --set event=Rome --dry-run

For AI agents and scripts (never blocks, never applies without --yes):
  dirust organize DIR --json
      exit 3 with a compact summary and error.details.plan_file
  dirust apply PLAN_FILE --yes --json
      applies exactly the reviewed plan (re-validated first)
  --detail adds the full action list to the JSON.";

/// Subcommands.
#[derive(Subcommand, Debug)]
pub enum Command {
    /// Sort a folder's files into subfolders using a template.
    #[command(after_help = ORGANIZE_HELP)]
    Organize {
        /// Folder to organize.
        dir: PathBuf,
        /// Template name or path to a .toml file (default: config `default_template`).
        #[arg(short, long, value_name = "NAME|FILE")]
        template: Option<String>,
        /// Existing folder to organize into (default: config `default_dest`, else DIR).
        #[arg(long, value_name = "DIR")]
        dest: Option<PathBuf>,
        /// Template variable, KEY=VALUE (repeatable).
        #[arg(long = "set", value_name = "KEY=VALUE")]
        set: Vec<String>,
        /// Also organize files in subfolders.
        #[arg(short = 'R', long)]
        recursive: bool,
        /// Skip entries whose name matches GLOB (repeatable; adds to config `exclude`).
        #[arg(long, value_name = "GLOB")]
        exclude: Vec<String>,
        /// Language of folder and month names (default: config `folder_language`).
        #[arg(long, value_name = "LANG", value_parser = ["en", "es"])]
        folder_lang: Option<String>,
        /// Show the plan without changing anything.
        #[arg(long)]
        dry_run: bool,
        /// Write the full plan to FILE instead of applying it.
        #[arg(long, value_name = "FILE")]
        plan_out: Option<PathBuf>,
        /// Include every action in the JSON output.
        #[arg(long)]
        detail: bool,
        /// Approve without asking.
        #[arg(long)]
        yes: bool,
    },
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
            Command::Organize { .. } => "organize",
            Command::Apply { .. } => "apply",
            Command::History { .. } => "history",
            Command::Undo { .. } => "undo",
        }
    }
}

/// Subcommand names, to label usage errors.
pub const COMMAND_NAMES: &[&str] = &["organize", "apply", "history", "undo"];
