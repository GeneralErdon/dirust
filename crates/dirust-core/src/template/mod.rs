//! Templates: path patterns, model, validation and the store.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};

use globset::GlobSet;
use serde::Serialize;

use crate::classify::{Category, extension_lower};

pub mod name_pattern;
mod parse;
pub mod pattern;
pub mod store;

use name_pattern::{Captures, NamePattern};
pub use parse::{parse_size, parse_template};
use pattern::PathPattern;

/// A parsed, valid template.
#[derive(Debug, Clone)]
pub struct Template {
    /// Template name (as written in the file).
    pub name: String,
    /// One-line description.
    pub description: String,
    /// Declared variables, in file order.
    pub vars: Vec<Var>,
    /// Rules; the first matching one wins.
    pub rules: Vec<Rule>,
    /// What to do with files no rule matches.
    pub fallback: Fallback,
}

/// A template variable (`[vars.NAME]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Var {
    /// Variable name.
    pub name: String,
    /// Question to ask for it (defaults to the name).
    pub prompt: String,
    /// Whether a value must be given. Defaults to true unless `default` is set.
    pub required: bool,
    /// Value used when none is given.
    pub default: Option<String>,
}

/// One rule: a matcher and the path files go to.
#[derive(Debug, Clone)]
pub struct Rule {
    /// Conditions, ANDed.
    pub matcher: Matcher,
    /// Destination folder pattern.
    pub path: PathPattern,
}

impl Rule {
    /// Whether the rule's `match.name` captures `year`, so the file's date
    /// comes from its name.
    pub fn captures_date(&self) -> bool {
        self.matcher
            .name
            .as_ref()
            .is_some_and(|n| n.date_captures().year)
    }

    /// Capture names of the rule's `match.name`, in pattern order.
    pub fn capture_names(&self) -> impl Iterator<Item = &str> {
        self.matcher
            .name
            .iter()
            .flat_map(NamePattern::capture_names)
    }
}

/// What happens to files no rule matches.
#[derive(Debug, Clone)]
pub enum Fallback {
    /// Leave them where they are (`no_rule` skip).
    Skip,
    /// Send them to this folder pattern.
    Path(PathPattern),
}

/// Match conditions of a rule. Empty conditions match everything.
#[derive(Debug, Clone, Default)]
pub struct Matcher {
    categories: Vec<Category>,
    extensions: Vec<String>,
    glob: Option<GlobSet>,
    min_size: Option<u64>,
    max_size: Option<u64>,
    name: Option<NamePattern>,
}

impl Matcher {
    /// Whether a file with this name, category and size matches. Name
    /// captures are checked with no upper bound on years.
    pub fn matches(&self, name: &OsStr, category: Category, size: u64) -> bool {
        let stem = self.name.as_ref().and_then(|_| stem_chars(name));
        self.match_captures(name, stem.as_deref(), category, size, i16::MAX)
            .is_some()
    }

    /// Match a file and return what `match.name` captured (empty without a
    /// name pattern). `stem` is the NFC stem from [`stem_chars`], computed
    /// once per file; `None` for a name that is not valid UTF-8, which never
    /// matches a name pattern other than `*`. Years above `max_year` are
    /// rejected.
    pub fn match_captures(
        &self,
        name: &OsStr,
        stem: Option<&[char]>,
        category: Category,
        size: u64,
        max_year: i16,
    ) -> Option<Captures<'_>> {
        if !self.categories.is_empty() && !self.categories.contains(&category) {
            return None;
        }
        if !self.extensions.is_empty() {
            let ext = extension_lower(name)?;
            if !self.extensions.contains(&ext) {
                return None;
            }
        }
        if self.glob.as_ref().is_some_and(|g| !g.is_match(name)) {
            return None;
        }
        if !(self.min_size.is_none_or(|min| size >= min)
            && self.max_size.is_none_or(|max| size <= max))
        {
            return None;
        }
        match &self.name {
            None => Some(Captures::default()),
            Some(p) if p.is_match_all() => Some(Captures::default()),
            Some(p) => p.match_stem(stem?, max_year),
        }
    }

    /// Whether the matcher has a `match.name` condition other than `*`, so
    /// callers must pass the stem.
    pub fn uses_name(&self) -> bool {
        self.name.as_ref().is_some_and(|n| !n.is_match_all())
    }

    /// Whether the matcher has no conditions at all (`match.name = "*"`
    /// counts as no condition).
    pub fn is_catch_all(&self) -> bool {
        self.categories.is_empty()
            && self.extensions.is_empty()
            && self.glob.is_none()
            && self.min_size.is_none()
            && self.max_size.is_none()
            && self.name.as_ref().is_none_or(NamePattern::is_match_all)
    }
}

/// The NFC stem of a file name (the name without its last extension), as
/// [`Matcher::match_captures`] takes it; `None` when not valid UTF-8.
pub fn stem_chars(name: &OsStr) -> Option<Vec<char>> {
    let stem = Path::new(name).file_stem()?.to_str()?;
    Some(name_pattern::nfc_chars(stem))
}

/// Severity of a validation issue.
#[derive(Serialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    /// The template cannot be used.
    Error,
    /// Usable, but probably not what was meant.
    Warning,
}

/// One problem found by validation (spec §6.8).
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct Issue {
    /// Stable code.
    pub code: &'static str,
    /// Error or warning.
    pub severity: Severity,
    /// Where: `rules[2].path`, `vars.event`, `name`…
    pub location: String,
    /// 1-based line, when the TOML parser gives one.
    pub line: Option<usize>,
    /// 1-based column, when the TOML parser gives one.
    pub column: Option<usize>,
    /// Human explanation.
    pub message: String,
}

impl Issue {
    pub(crate) fn error(
        code: &'static str,
        location: impl Into<String>,
        message: impl Into<String>,
    ) -> Issue {
        Issue {
            code,
            severity: Severity::Error,
            location: location.into(),
            line: None,
            column: None,
            message: message.into(),
        }
    }

    pub(crate) fn warning(
        code: &'static str,
        location: impl Into<String>,
        message: impl Into<String>,
    ) -> Issue {
        Issue {
            severity: Severity::Warning,
            ..Issue::error(code, location, message)
        }
    }
}

/// Why a template could not be found, loaded or created.
#[derive(thiserror::Error, Debug)]
pub enum TemplateError {
    /// No user or built-in template has this name.
    #[error("template `{name}` not found")]
    NotFound {
        /// The requested name.
        name: String,
        /// Every template name that exists.
        available: Vec<String>,
    },
    /// The template has validation errors.
    #[error("template is invalid ({} issue(s))", .0.len())]
    Invalid(Vec<Issue>),
    /// A name that cannot be used for a template file.
    #[error("invalid template name `{0}` (use 1-64 letters, digits, `-` or `_`)")]
    InvalidName(String),
    /// `template new` would overwrite this file.
    #[error("template already exists: {}", .0.display())]
    Exists(PathBuf),
    /// Reading or writing a template file failed.
    #[error("cannot access template {}: {source}", path.display())]
    Io {
        /// The file or directory.
        path: PathBuf,
        /// The cause.
        source: io::Error,
    },
}

/// Why `--set` values do not fit a template.
#[derive(thiserror::Error, Debug, Clone, PartialEq, Eq)]
pub enum VarError {
    /// Required variables without a value.
    #[error("missing value for variable(s): {}", names(.0))]
    Missing(Vec<Var>),
    /// A `--set` key the template does not declare.
    #[error("the template has no variable `{0}`")]
    Unknown(String),
}

fn names(vars: &[Var]) -> String {
    vars.iter()
        .map(|v| v.name.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

/// Combine `--set` values with the template's declarations: unknown keys are
/// an error, defaults fill in, required variables without a value are
/// reported together. An optional variable with no value renders as empty
/// (a `_` folder after sanitization).
pub fn resolve_vars(
    template: &Template,
    set: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>, VarError> {
    if let Some(unknown) = set
        .keys()
        .find(|k| !template.vars.iter().any(|v| &v.name == *k))
    {
        return Err(VarError::Unknown(unknown.clone()));
    }
    let mut resolved = BTreeMap::new();
    let mut missing = Vec::new();
    for var in &template.vars {
        let value = set.get(&var.name).or(var.default.as_ref());
        match value {
            Some(value) => {
                resolved.insert(var.name.clone(), value.clone());
            }
            None if var.required => missing.push(var.clone()),
            None => {
                resolved.insert(var.name.clone(), String::new());
            }
        }
    }
    if missing.is_empty() {
        Ok(resolved)
    } else {
        Err(VarError::Missing(missing))
    }
}
