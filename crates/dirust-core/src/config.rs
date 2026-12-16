//! `config.toml`: strict loading and comment-preserving edits (spec §5).

use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::Serialize;
use toml::{Table, Value};

use crate::names::FolderLanguage;
use crate::paths::AppDirs;

/// Effective configuration.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// Approve non-destructive plans without asking, in a terminal only.
    pub auto_approve: bool,
    /// Language of template folder and month names.
    pub folder_language: FolderLanguage,
    /// Destination when `organize` gets no `--dest` (`None`: the source).
    pub default_dest: Option<PathBuf>,
    /// Template when `organize` gets no `-t`.
    pub default_template: String,
    /// Entry-name globs never scanned.
    pub exclude: Vec<String>,
    /// Scan dot-files and hidden entries.
    pub include_hidden: bool,
    /// Above this many actions, the human preview summarizes per folder.
    pub list_threshold: usize,
    /// Files modified more recently than this are skipped as `in_use`.
    pub min_age_secs: u64,
}

impl Default for Config {
    fn default() -> Config {
        Config {
            auto_approve: false,
            folder_language: FolderLanguage::En,
            default_dest: None,
            default_template: "by-type".to_owned(),
            exclude: vec![".git".to_owned(), "node_modules".to_owned()],
            include_hidden: false,
            list_threshold: 50,
            min_age_secs: 60,
        }
    }
}

/// Every config key, in file order.
pub const CONFIG_KEYS: [&str; 8] = [
    "auto_approve",
    "folder_language",
    "default_dest",
    "default_template",
    "exclude",
    "include_hidden",
    "list_threshold",
    "min_age_secs",
];

/// Why the config cannot be read or changed.
#[derive(thiserror::Error, Debug)]
pub enum ConfigError {
    /// A key dirust does not know.
    #[error("unknown config key `{key}` (known: {})", CONFIG_KEYS.join(", "))]
    UnknownKey {
        /// The key.
        key: String,
    },
    /// A known key with a wrong type or value.
    #[error("invalid value for `{key}`: {reason}")]
    Invalid {
        /// The key.
        key: String,
        /// What is wrong.
        reason: String,
    },
    /// The file cannot be read or written.
    #[error("cannot access config {}: {source}", path.display())]
    Io {
        /// The file.
        path: PathBuf,
        /// The cause.
        source: io::Error,
    },
    /// The file is not valid TOML.
    #[error("config is not valid TOML: {message}")]
    Syntax {
        /// Parser message.
        message: String,
    },
}

impl ConfigError {
    /// The key the error is about, when there is one.
    pub fn key(&self) -> Option<&str> {
        match self {
            ConfigError::UnknownKey { key } | ConfigError::Invalid { key, .. } => Some(key),
            ConfigError::Io { .. } | ConfigError::Syntax { .. } => None,
        }
    }
}

/// `config_dir/config.toml`.
pub fn config_path(dirs: &AppDirs) -> PathBuf {
    dirs.config_dir.join("config.toml")
}

/// `config_dir/templates`.
pub fn templates_dir(dirs: &AppDirs) -> PathBuf {
    dirs.config_dir.join("templates")
}

/// Load `path`; a missing file gives the defaults.
pub fn load(path: &Path) -> Result<Config, ConfigError> {
    match read_text(path)? {
        Some(text) => parse_config(&text),
        None => Ok(Config::default()),
    }
}

fn read_text(path: &Path) -> Result<Option<String>, ConfigError> {
    let read = crate::fsops::open_regular(path).and_then(|mut file| {
        let mut text = String::new();
        io::Read::read_to_string(&mut file, &mut text).map(|_| text)
    });
    match read {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(ConfigError::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

fn parse_config(text: &str) -> Result<Config, ConfigError> {
    let table = toml::from_str::<Table>(text).map_err(|e| ConfigError::Syntax {
        message: e.message().to_owned(),
    })?;
    let mut config = Config::default();
    for (key, value) in &table {
        apply(&mut config, key, value)?;
    }
    Ok(config)
}

fn invalid(key: &str, reason: impl Into<String>) -> ConfigError {
    ConfigError::Invalid {
        key: key.to_owned(),
        reason: reason.into(),
    }
}

/// Glob used for `exclude` entries (case-insensitive, entry names).
pub(crate) fn exclude_glob(text: &str) -> Result<globset::Glob, globset::Error> {
    globset::GlobBuilder::new(text)
        .case_insensitive(true)
        .literal_separator(true)
        .build()
}

fn apply(config: &mut Config, key: &str, value: &Value) -> Result<(), ConfigError> {
    let boolean = || {
        value
            .as_bool()
            .ok_or_else(|| invalid(key, "expected true or false"))
    };
    let count = || {
        value
            .as_integer()
            .and_then(|n| u64::try_from(n).ok())
            .ok_or_else(|| invalid(key, "expected a whole number of at least 0"))
    };
    let string = || {
        value
            .as_str()
            .ok_or_else(|| invalid(key, "expected a string"))
    };
    match key {
        "auto_approve" => config.auto_approve = boolean()?,
        "include_hidden" => config.include_hidden = boolean()?,
        "folder_language" => {
            config.folder_language = FolderLanguage::parse(string()?)
                .ok_or_else(|| invalid(key, "expected \"en\" or \"es\""))?;
        }
        "default_dest" => {
            let text = string()?;
            config.default_dest = if text.is_empty() {
                None
            } else {
                let path = PathBuf::from(text);
                if !path.is_absolute() {
                    return Err(invalid(key, "expected an absolute path, or \"\" for none"));
                }
                if path.exists() && !path.is_dir() {
                    return Err(invalid(key, "exists but is not a directory"));
                }
                Some(path)
            };
        }
        "default_template" => {
            let text = string()?;
            if text.is_empty() {
                return Err(invalid(key, "expected a template name"));
            }
            text.clone_into(&mut config.default_template);
        }
        "exclude" => {
            let items = value
                .as_array()
                .ok_or_else(|| invalid(key, "expected a list of globs"))?;
            let mut globs = Vec::with_capacity(items.len());
            for item in items {
                let glob = item
                    .as_str()
                    .ok_or_else(|| invalid(key, "expected a list of strings"))?;
                exclude_glob(glob).map_err(|e| invalid(key, format!("bad glob `{glob}`: {e}")))?;
                globs.push(glob.to_owned());
            }
            config.exclude = globs;
        }
        "list_threshold" => {
            config.list_threshold =
                usize::try_from(count()?).map_err(|_| invalid(key, "number too large"))?;
        }
        "min_age_secs" => config.min_age_secs = count()?,
        _ => {
            return Err(ConfigError::UnknownKey {
                key: key.to_owned(),
            });
        }
    }
    Ok(())
}

/// The effective value of `key` as JSON (`default_dest` unset is `""`).
pub fn get(config: &Config, key: &str) -> Result<serde_json::Value, ConfigError> {
    use serde_json::json;
    Ok(match key {
        "auto_approve" => json!(config.auto_approve),
        "folder_language" => json!(config.folder_language.as_str()),
        "default_dest" => json!(
            config
                .default_dest
                .as_deref()
                .map(|p| p.to_string_lossy())
                .unwrap_or_default()
        ),
        "default_template" => json!(config.default_template),
        "exclude" => json!(config.exclude),
        "include_hidden" => json!(config.include_hidden),
        "list_threshold" => json!(config.list_threshold),
        "min_age_secs" => json!(config.min_age_secs),
        _ => {
            return Err(ConfigError::UnknownKey {
                key: key.to_owned(),
            });
        }
    })
}

/// Turn command-line text into the TOML value for `key`.
fn value_from_text(key: &str, text: &str) -> Result<toml_edit::Value, ConfigError> {
    let int = || {
        text.trim()
            .parse::<i64>()
            .ok()
            .filter(|n| *n >= 0)
            .ok_or_else(|| invalid(key, "expected a whole number of at least 0"))
    };
    Ok(match key {
        "auto_approve" | "include_hidden" => match text.trim().to_ascii_lowercase().as_str() {
            "true" => true.into(),
            "false" => false.into(),
            _ => return Err(invalid(key, "expected true or false")),
        },
        "list_threshold" | "min_age_secs" => int()?.into(),
        "exclude" => {
            let items = text
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect::<toml_edit::Array>();
            items.into()
        }
        "folder_language" | "default_dest" | "default_template" => text.into(),
        _ => {
            return Err(ConfigError::UnknownKey {
                key: key.to_owned(),
            });
        }
    })
}

/// Validate and write `key = value`, keeping the rest of the file (comments
/// included). A symlinked config file stays a symlink: its target is edited.
pub fn set(path: &Path, key: &str, value: &str) -> Result<Config, ConfigError> {
    let item = value_from_text(key, value)?;
    let target = match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            std::fs::canonicalize(path).map_err(|source| ConfigError::Io {
                path: path.to_path_buf(),
                source,
            })?
        }
        _ => path.to_path_buf(),
    };
    // Read-modify-write under an exclusive lock, so concurrent `set`s of
    // different keys never lose each other's change.
    let _lock = lock_beside(&target)?;
    let text = read_text(&target)?.unwrap_or_default();
    let mut doc = text
        .parse::<toml_edit::DocumentMut>()
        .map_err(|e| ConfigError::Syntax {
            message: e.message().to_owned(),
        })?;
    doc[key] = toml_edit::Item::Value(item);
    let new_text = doc.to_string();
    let config = parse_config(&new_text)?;
    write_atomically(&target, new_text.as_bytes())?;
    Ok(config)
}

/// Lock `.{name}.lock` next to `target` (created if needed), waiting for
/// other writers; released when the returned file is dropped.
fn lock_beside(target: &Path) -> Result<std::fs::File, ConfigError> {
    let dir = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "config.toml".to_owned());
    let path = dir.join(format!(".{name}.lock"));
    let io_err = |source| ConfigError::Io {
        path: path.clone(),
        source,
    };
    std::fs::create_dir_all(dir).map_err(io_err)?;
    let file = std::fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .map_err(io_err)?;
    file.lock().map_err(io_err)?;
    Ok(file)
}

fn write_atomically(target: &Path, bytes: &[u8]) -> Result<(), ConfigError> {
    let io_err = |path: &Path| {
        let path = path.to_path_buf();
        move |source| ConfigError::Io { path, source }
    };
    let dir = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir).map_err(io_err(dir))?;
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let temp = dir.join(format!(".{name}.dirust-tmp-{}", std::process::id()));
    let result = (|| {
        let mut file = std::fs::File::options()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temp, target)?;
        sync_dir(dir)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result.map_err(io_err(target))
}

#[cfg(unix)]
fn sync_dir(dir: &Path) -> io::Result<()> {
    std::fs::File::open(dir)?.sync_all()
}

#[cfg(not(unix))]
fn sync_dir(_dir: &Path) -> io::Result<()> {
    Ok(())
}
