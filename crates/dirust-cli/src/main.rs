//! `dirust`: organize and clean directories safely.

mod cli;
mod commands;
mod confirm;
mod exit;
mod output;
mod profile_json;
mod summary;
mod usage_view;

use std::ffi::OsString;
use std::process::ExitCode;

use clap::Parser;
use clap::error::ErrorKind;

use crate::cli::{COMMAND_NAMES, Cli};
use crate::commands::{Ctx, dispatch};
use crate::exit::ExitStatus;
use crate::output::{CliError, ErrorCode, emit};

fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().collect();
    let cli = match Cli::try_parse_from(&args) {
        Ok(cli) => cli,
        Err(err) => return usage_error(&err, &args).into(),
    };
    let ctx = Ctx {
        json: cli.json,
        quiet: cli.quiet,
        no_input: cli.no_input,
    };
    let name = cli.command.name();
    emit(ctx.json, ctx.quiet, name, dispatch(&ctx, &cli.command)).into()
}

/// Bad command line: clap's text, or one JSON document when `--json` was given.
fn usage_error(err: &clap::Error, args: &[OsString]) -> ExitStatus {
    if matches!(
        err.kind(),
        ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
    ) {
        let _ = err.print();
        return ExitStatus::Success;
    }
    if !args.iter().skip(1).any(|a| a == "--json") {
        let _ = err.print();
        return ExitStatus::Usage;
    }
    let command = args
        .iter()
        .skip(1)
        .filter_map(|a| a.to_str())
        .find(|a| COMMAND_NAMES.contains(a))
        .unwrap_or("dirust");
    let message = err.render().to_string();
    emit(
        true,
        false,
        command,
        Err(CliError::new(ErrorCode::UsageError, message.trim_end())),
    )
}
