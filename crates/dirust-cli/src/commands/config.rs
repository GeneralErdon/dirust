//! `dirust config …`: builds `AppDirs` itself so a broken config can still
//! be located and repaired.

use dirust_core::config::{self, config_path};
use dirust_core::pathcodec::path_to_json;
use dirust_core::paths::AppDirs;
use serde_json::{Value, json};

use super::Ctx;
use crate::cli::ConfigCmd;
use crate::confirm::{ask, interactive};
use crate::exit::ExitStatus;
use crate::output::{CliError, ErrorCode, Success};

pub fn run(ctx: &Ctx, action: &ConfigCmd) -> Result<Success, CliError> {
    let dirs = AppDirs::discover()?;
    let path = config_path(&dirs);
    match action {
        ConfigCmd::Path => Ok(Success {
            data: json!({ "path": path_to_json(&path) }),
            human: format!("{}\n", path.display()),
            exit: ExitStatus::Success,
        }),
        ConfigCmd::Get { key } => {
            let value = config::get(&config::load(&path)?, key)?;
            Ok(Success {
                human: format!("{}\n", human_value(&value)),
                data: json!({ "key": key, "value": value }),
                exit: ExitStatus::Success,
            })
        }
        ConfigCmd::Set { key, value } => {
            if key == "auto_approve" && enables(value) {
                confirm_auto_approve(ctx)?;
            }
            let updated = config::set(&path, key, value)?;
            let value = config::get(&updated, key)?;
            Ok(Success {
                human: format!("{key} = {}\n", human_value(&value)),
                data: json!({ "key": key, "value": value, "path": path_to_json(&path) }),
                exit: ExitStatus::Success,
            })
        }
    }
}

/// Whether `value` turns a boolean on, exactly as `config::set` reads it
/// (anything else is left to `config::set` to reject before asking).
fn enables(value: &str) -> bool {
    value.trim().eq_ignore_ascii_case("true")
}

/// Enabling auto-approve needs a person at a terminal, never an agent.
fn confirm_auto_approve(ctx: &Ctx) -> Result<(), CliError> {
    if ctx.json || !interactive(ctx.no_input) {
        return Err(CliError::new(
            ErrorCode::ConfirmationRequired,
            "auto_approve can only be enabled by a person in a terminal; nothing was changed",
        ));
    }
    if ask("Enable auto-approve for non-destructive plans? [y/N] ") {
        Ok(())
    } else {
        Err(CliError::new(
            ErrorCode::ConfirmationRequired,
            "not confirmed; nothing was changed",
        ))
    }
}

fn human_value(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Array(items) => items.iter().map(human_value).collect::<Vec<_>>().join(", "),
        other => other.to_string(),
    }
}
