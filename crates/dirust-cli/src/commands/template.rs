//! `dirust template …`: never loads the config.

use std::fmt::Write as _;

use dirust_core::config::templates_dir;
use dirust_core::pathcodec::path_to_json;
use dirust_core::paths::AppDirs;
use dirust_core::template::store::{TemplateSource, TemplateStore};
use dirust_core::template::{TemplateError, parse_template};
use serde_json::json;

use crate::cli::TemplateCmd;
use crate::exit::ExitStatus;
use crate::output::{CliError, Success};

pub fn run(action: &TemplateCmd) -> Result<Success, CliError> {
    let dirs = AppDirs::discover()?;
    let store = TemplateStore::new(templates_dir(&dirs));
    match action {
        TemplateCmd::List => list(&store),
        TemplateCmd::Show { name } => show(&store, name),
        TemplateCmd::New { name, from } => new(&store, name, from.as_deref()),
        TemplateCmd::Validate { target } => validate(&store, target),
        TemplateCmd::Path => Ok(Success {
            data: json!({ "path": path_to_json(store.user_dir()) }),
            human: format!("{}\n", store.user_dir().display()),
            exit: ExitStatus::Success,
        }),
    }
}

fn source_str(source: TemplateSource) -> &'static str {
    match source {
        TemplateSource::Builtin => "builtin",
        TemplateSource::User => "user",
        TemplateSource::File => "file",
    }
}

fn list(store: &TemplateStore) -> Result<Success, CliError> {
    let templates = store.list()?;
    let width = templates.iter().map(|t| t.name.len()).max().unwrap_or(0);
    let mut human = String::new();
    for t in &templates {
        let shadows = if t.shadows_builtin {
            " (replaces built-in)"
        } else {
            ""
        };
        let _ = writeln!(
            human,
            "{:width$}  {:7}  {}{shadows}",
            t.name,
            source_str(t.source),
            t.description
        );
    }
    Ok(Success {
        data: json!({ "templates": templates }),
        human,
        exit: ExitStatus::Success,
    })
}

fn show(store: &TemplateStore, name: &str) -> Result<Success, CliError> {
    let (toml, source) = store.resolve(name)?;
    let mut human = toml.clone();
    if !human.ends_with('\n') {
        human.push('\n');
    }
    Ok(Success {
        data: json!({ "name": name, "source": source, "toml": toml }),
        human,
        exit: ExitStatus::Success,
    })
}

fn new(store: &TemplateStore, name: &str, from: Option<&str>) -> Result<Success, CliError> {
    let path = store.create(name, from)?;
    Ok(Success {
        data: json!({ "path": path_to_json(&path) }),
        human: format!("created {}\n", path.display()),
        exit: ExitStatus::Success,
    })
}

fn validate(store: &TemplateStore, target: &str) -> Result<Success, CliError> {
    let (text, _) = store.resolve(target)?;
    let (_, warnings) = parse_template(&text).map_err(TemplateError::Invalid)?;
    let mut human = format!("{target}: valid\n");
    for w in &warnings {
        let _ = writeln!(
            human,
            "  warning ({}) at {}: {}",
            w.code, w.location, w.message
        );
    }
    Ok(Success {
        data: json!({ "valid": true, "issues": warnings }),
        human,
        exit: ExitStatus::Success,
    })
}
