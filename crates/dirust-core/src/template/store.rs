//! Where templates come from: built-ins embedded in the binary, the user
//! template directory, or a file path.

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use serde::Serialize;

use super::{Issue, Template, TemplateError, parse_template};
use crate::names::RESERVED_WINDOWS;

const BUILTINS: [(&str, &str); 6] = [
    ("by-type", include_str!("builtin/by-type.toml")),
    ("by-date", include_str!("builtin/by-date.toml")),
    ("photos", include_str!("builtin/photos.toml")),
    ("photos-trip", include_str!("builtin/photos-trip.toml")),
    ("documents", include_str!("builtin/documents.toml")),
    ("downloads", include_str!("builtin/downloads.toml")),
];

/// Template files larger than this are refused instead of read.
const MAX_TEMPLATE_BYTES: u64 = 1024 * 1024;

/// Where a template was found.
#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum TemplateSource {
    /// Embedded in dirust.
    Builtin,
    /// The user template directory.
    User,
    /// A file path given directly.
    File,
}

/// One entry of `template list`.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct TemplateInfo {
    /// Name to pass to `-t`.
    pub name: String,
    /// Description, or `(invalid: N issue(s))`.
    pub description: String,
    /// Built-in or user.
    pub source: TemplateSource,
    /// Whether this user template hides a built-in of the same name.
    pub shadows_builtin: bool,
}

/// Built-in templates plus the user's template directory.
#[derive(Debug, Clone)]
pub struct TemplateStore {
    user_dir: PathBuf,
}

impl TemplateStore {
    /// A store reading user templates from `user_dir`.
    pub fn new(user_dir: PathBuf) -> TemplateStore {
        TemplateStore { user_dir }
    }

    /// The user template directory.
    pub fn user_dir(&self) -> &Path {
        &self.user_dir
    }

    /// Every template, user ones shadowing built-ins, sorted by name.
    pub fn list(&self) -> Result<Vec<TemplateInfo>, TemplateError> {
        let mut out: Vec<TemplateInfo> = BUILTINS
            .iter()
            .map(|(name, text)| TemplateInfo {
                name: (*name).to_owned(),
                description: describe(text),
                source: TemplateSource::Builtin,
                shadows_builtin: false,
            })
            .collect();
        for (name, path) in self.user_files()? {
            let description = match read_capped(&path) {
                Ok(text) => describe(&text),
                Err(TemplateError::Invalid(issues)) => invalid_label(issues.len()),
                Err(e) => return Err(e),
            };
            let info = TemplateInfo {
                shadows_builtin: is_builtin(&name),
                name,
                description,
                source: TemplateSource::User,
            };
            match out.iter_mut().find(|i| i.name == info.name) {
                Some(slot) => *slot = info,
                None => out.push(info),
            }
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    /// `(name, path)` of each `*.toml` in the user dir with a valid name.
    fn user_files(&self) -> Result<Vec<(String, PathBuf)>, TemplateError> {
        let entries = match std::fs::read_dir(&self.user_dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(source) => {
                return Err(TemplateError::Io {
                    path: self.user_dir.clone(),
                    source,
                });
            }
        };
        let mut files = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|source| TemplateError::Io {
                path: self.user_dir.clone(),
                source,
            })?;
            let path = entry.path();
            let Some(name) = path
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|n| n.strip_suffix(".toml"))
            else {
                continue;
            };
            if is_valid_name(name) && path.is_file() {
                files.push((name.to_owned(), path));
            }
        }
        Ok(files)
    }

    /// The TOML text for `spec`: a file path (contains `/` or `\`, or ends in
    /// `.toml`), else a user template, else a built-in.
    pub fn resolve(&self, spec: &str) -> Result<(String, TemplateSource), TemplateError> {
        if is_path_spec(spec) {
            return Ok((read_capped(Path::new(spec))?, TemplateSource::File));
        }
        if is_valid_name(spec) {
            let path = self.user_path(spec);
            if path.is_file() {
                return Ok((read_capped(&path)?, TemplateSource::User));
            }
        }
        if let Some((_, text)) = BUILTINS.iter().find(|(name, _)| *name == spec) {
            return Ok(((*text).to_owned(), TemplateSource::Builtin));
        }
        let available = self.list()?.into_iter().map(|i| i.name).collect();
        Err(TemplateError::NotFound {
            name: spec.to_owned(),
            available,
        })
    }

    /// Resolve and validate.
    pub fn load(&self, spec: &str) -> Result<Template, TemplateError> {
        let (text, _) = self.resolve(spec)?;
        parse_template(&text)
            .map(|(template, _)| template)
            .map_err(TemplateError::Invalid)
    }

    /// Write a new user template named `name` (a skeleton, or a copy of
    /// `from` with its name changed). Never overwrites.
    pub fn create(&self, name: &str, from: Option<&str>) -> Result<PathBuf, TemplateError> {
        if !is_valid_name(name) {
            return Err(TemplateError::InvalidName(name.to_owned()));
        }
        let text = match from {
            Some(source) => {
                let (text, _) = self.resolve(source)?;
                rename_template(&text, name)?
            }
            None => skeleton(name),
        };
        let io_err = |path: &Path| {
            let path = path.to_path_buf();
            move |source| TemplateError::Io { path, source }
        };
        std::fs::create_dir_all(&self.user_dir).map_err(io_err(&self.user_dir))?;
        let path = self.user_path(name);
        let mut file = match std::fs::File::options()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                return Err(TemplateError::Exists(path));
            }
            Err(source) => return Err(TemplateError::Io { path, source }),
        };
        file.write_all(text.as_bytes())
            .and_then(|()| file.sync_all())
            .map_err(io_err(&path))?;
        Ok(path)
    }

    fn user_path(&self, name: &str) -> PathBuf {
        self.user_dir.join(format!("{name}.toml"))
    }
}

fn is_builtin(name: &str) -> bool {
    BUILTINS.iter().any(|(n, _)| *n == name)
}

fn is_path_spec(spec: &str) -> bool {
    spec.contains(['/', '\\']) || spec.ends_with(".toml")
}

/// `[A-Za-z0-9_-]{1,64}` and not a Windows device name.
fn is_valid_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        && !RESERVED_WINDOWS
            .iter()
            .any(|r| r.eq_ignore_ascii_case(name))
}

fn invalid_label(count: usize) -> String {
    format!("(invalid: {count} issue(s))")
}

fn describe(text: &str) -> String {
    match parse_template(text) {
        Ok((template, _)) => template.description,
        Err(issues) => invalid_label(issues.len()),
    }
}

fn read_capped(path: &Path) -> Result<String, TemplateError> {
    let io_err = |source| TemplateError::Io {
        path: path.to_path_buf(),
        source,
    };
    let file = crate::fsops::open_regular(path).map_err(io_err)?;
    let mut bytes = Vec::new();
    file.take(MAX_TEMPLATE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(io_err)?;
    if bytes.len() as u64 > MAX_TEMPLATE_BYTES {
        return Err(TemplateError::Invalid(vec![Issue::error(
            "syntax",
            "",
            format!(
                "template file is larger than {} KiB",
                MAX_TEMPLATE_BYTES / 1024
            ),
        )]));
    }
    String::from_utf8(bytes).map_err(|_| {
        TemplateError::Invalid(vec![Issue::error(
            "syntax",
            "",
            "template file is not valid UTF-8",
        )])
    })
}

fn rename_template(text: &str, name: &str) -> Result<String, TemplateError> {
    let mut doc = text.parse::<toml_edit::DocumentMut>().map_err(|e| {
        TemplateError::Invalid(vec![Issue::error("syntax", "", e.message().to_owned())])
    })?;
    doc["name"] = toml_edit::value(name);
    Ok(doc.to_string())
}

fn skeleton(name: &str) -> String {
    format!(
        r#"name = "{name}"
description = "My template"

# Variables are passed with --set key=value:
# [vars.event]
# prompt = "Event name"

# The first matching rule wins. Conditions: category, extensions, glob,
# min_size, max_size. Placeholders: {{year}} {{month:02}} {{day}}
# {{month_name}} {{category}} {{category.video}} {{ext}} {{stem}}.
[[rules]]
match = {{}}
path = "{{category}}"

# Files no rule matches: action = "skip" or path = "Other".
[fallback]
action = "skip"
"#
    )
}
