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

For AI agents and scripts (never applies without --yes; --no-input never waits,
even when a terminal is attached):
  dirust organize DIR --json --no-input
      exit 3 with a compact summary and error.details.plan_file
  dirust apply PLAN_FILE --yes --json
      applies exactly the reviewed plan (re-validated first)
  --detail adds the full action list to the JSON.

Leftovers and hand placement:
  dirust organize DIR -t NAME --leftovers --dry-run --json --no-input
      lists the files no rule places, as relative paths
  dirust organize DIR -t NAME --assign assign.json --json --no-input
      assign.json: {\"version\": 1, \"assign\": {\"IMG_2041.jpg\": \"Memories/Ana\"}}
      hand-placed files stay put on later runs (--include-hand-placed moves them)";

const SCAN_HELP: &str = "\
Examples:
  dirust scan ~/Photos                 what is in the folder, for people
  dirust scan ~/Photos -R --json       a compact profile (at most 16 KiB) for AI agents
  dirust scan ~/Photos --no-examples   without any file name or word from one

Each name shape comes with a pattern to use as match.name in a template; rename
its captures first ({w0:a} -> {event:a}).";

const USAGE_HELP: &str = "\
Examples:
  dirust usage ~/Projects                    what takes space, for people
  dirust usage ~/Projects --depth 4 --top 20
  dirust usage ~/Projects --json             the same for scripts and AI agents

Everything counts: hidden files, projects and folders excluded in the config.
Sizes are what files take on disk. Copies that share their data (btrfs or APFS
clones) and btrfs compression are not deducted, so deleting may free less.
Symlinks are not followed; other filesystems and btrfs subvolumes inside are
listed, not entered.";

const TEMPLATE_HELP: &str = "\
Examples:
  dirust template list
  dirust template show by-date
  dirust template new trips --from photos-trip   then edit the printed path
  dirust template validate ./my-template.toml
  dirust organize ~/Pictures -t trips --set event=Rome --dry-run";

const CONFIG_HELP: &str = "\
Keys: default_template, folder_language, default_dest, include_hidden,
      min_age_secs, list_threshold, exclude, auto_approve

Examples:
  dirust config get folder_language
  dirust config set folder_language es
  dirust config set default_template by-date
  dirust config path

auto_approve applies only when a person runs dirust in a terminal; it can be
enabled only from a terminal, never under --json or --no-input.";

/// A number between `MIN` and `MAX`.
fn in_range<const MIN: usize, const MAX: usize>(text: &str) -> Result<usize, String> {
    text.parse()
        .ok()
        .filter(|n| (MIN..=MAX).contains(n))
        .ok_or_else(|| format!("must be a number from {MIN} to {MAX}"))
}

/// `dirust template …`.
#[derive(Subcommand, Debug)]
pub enum TemplateCmd {
    /// List built-in and user templates.
    List,
    /// Print a template's TOML.
    Show {
        /// Template name or path to a .toml file.
        name: String,
    },
    /// Create a user template (a skeleton, or a copy of --from).
    New {
        /// Name of the new template (letters, digits, `-`, `_`).
        name: String,
        /// Template to copy.
        #[arg(long, value_name = "NAME|FILE")]
        from: Option<String>,
    },
    /// Check a template and report every issue.
    Validate {
        /// Template name or path to a .toml file.
        target: String,
    },
    /// Print the user template folder.
    Path,
}

/// `dirust config …`.
#[derive(Subcommand, Debug)]
pub enum ConfigCmd {
    /// Print the effective value of a key.
    Get {
        /// Config key.
        key: String,
    },
    /// Validate and store a value (comments in the file are kept).
    Set {
        /// Config key.
        key: String,
        /// New value (lists: comma-separated).
        value: String,
    },
    /// Print the config file path.
    Path,
}

/// Subcommands.
#[derive(Subcommand, Debug)]
pub enum Command {
    /// Manage organize templates.
    #[command(after_help = TEMPLATE_HELP)]
    Template {
        #[command(subcommand)]
        action: TemplateCmd,
    },
    /// Read or change settings.
    #[command(after_help = CONFIG_HELP)]
    Config {
        #[command(subcommand)]
        action: ConfigCmd,
    },
    /// Show what is in a folder: types, dates and name shapes (read-only).
    #[command(after_help = SCAN_HELP)]
    Scan {
        /// Folder to look at.
        dir: PathBuf,
        /// Also look into subfolders.
        #[arg(short = 'R', long)]
        recursive: bool,
        /// Skip entries whose name matches GLOB (repeatable; adds to config `exclude`).
        #[arg(long, value_name = "GLOB")]
        exclude: Vec<String>,
        /// Leave out file names and the words in them.
        #[arg(long)]
        no_examples: bool,
    },
    /// Show what takes space in a folder (read-only).
    #[command(after_help = USAGE_HELP)]
    Usage {
        /// Folder to measure.
        dir: PathBuf,
        /// Levels of subfolders in the tree, 0 to 100 (0: no tree).
        #[arg(long, value_name = "N", default_value_t = 2, value_parser = in_range::<0, 100>)]
        depth: usize,
        /// Most entries per list and per folder of the tree, 1 to 1000.
        #[arg(long, value_name = "N", default_value_t = 10, value_parser = in_range::<1, 1000>)]
        top: usize,
    },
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
        /// List the files no rule places (relative paths, for --assign).
        #[arg(long)]
        leftovers: bool,
        /// Place files by hand: a JSON assignment file (`-` reads stdin).
        #[arg(long, value_name = "FILE")]
        assign: Option<PathBuf>,
        /// Also move files placed by hand earlier.
        #[arg(long)]
        include_hand_placed: bool,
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
            Command::Scan { .. } => "scan",
            Command::Usage { .. } => "usage",
            Command::Organize { .. } => "organize",
            Command::Apply { .. } => "apply",
            Command::History { .. } => "history",
            Command::Undo { .. } => "undo",
            Command::Template { action } => match action {
                TemplateCmd::List => "template list",
                TemplateCmd::Show { .. } => "template show",
                TemplateCmd::New { .. } => "template new",
                TemplateCmd::Validate { .. } => "template validate",
                TemplateCmd::Path => "template path",
            },
            Command::Config { action } => match action {
                ConfigCmd::Get { .. } => "config get",
                ConfigCmd::Set { .. } => "config set",
                ConfigCmd::Path => "config path",
            },
        }
    }
}

/// Subcommand names, to label usage errors.
pub const COMMAND_NAMES: &[&str] = &[
    "scan", "usage", "organize", "apply", "history", "undo", "template", "config",
];
