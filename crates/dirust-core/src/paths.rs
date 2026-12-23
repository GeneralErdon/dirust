//! Standard app directories, protected paths and path-shape checks.

use std::ffi::{OsStr, OsString};
use std::path::{Component, Path, PathBuf};

/// Where dirust keeps its config and data (journal, lock).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppDirs {
    /// Config dir (templates, `config.toml`).
    pub config_dir: PathBuf,
    /// Data dir (journal, apply lock).
    pub data_dir: PathBuf,
}

/// Errors resolving or checking paths.
#[derive(thiserror::Error, Debug, Clone, PartialEq, Eq)]
pub enum PathsError {
    /// A path that must be absolute is relative.
    #[error("path is not absolute: {}", .0.display())]
    NotAbsolute(PathBuf),
    /// A path contains `.` or `..` components.
    #[error("path is not normalized: {}", .0.display())]
    NotNormalized(PathBuf),
    /// The home directory could not be determined.
    #[error("cannot determine the home directory")]
    NoHome,
}

const ENV_CONFIG_DIR: &str = "DIRUST_CONFIG_DIR";
const ENV_DATA_DIR: &str = "DIRUST_DATA_DIR";

impl AppDirs {
    /// Standard dirs, overridable with `DIRUST_CONFIG_DIR` / `DIRUST_DATA_DIR`.
    pub fn discover() -> Result<AppDirs, PathsError> {
        AppDirs::discover_from(|key| std::env::var_os(key))
    }

    /// Like [`AppDirs::discover`] with an injectable environment. Overrides are
    /// used only when set to an absolute path.
    pub fn discover_from(env: impl Fn(&str) -> Option<OsString>) -> Result<AppDirs, PathsError> {
        let absolute = |key: &str| env(key).map(PathBuf::from).filter(|p| p.is_absolute());
        let config_override = absolute(ENV_CONFIG_DIR);
        let data_override = absolute(ENV_DATA_DIR);
        let project = || directories::ProjectDirs::from("", "", "dirust").ok_or(PathsError::NoHome);
        let config_dir = match config_override {
            Some(dir) => dir,
            None => project()?.config_dir().to_path_buf(),
        };
        let data_dir = match data_override {
            Some(dir) => dir,
            None => project()?.data_dir().to_path_buf(),
        };
        Ok(AppDirs {
            config_dir,
            data_dir,
        })
    }

    /// `data_dir/journal.db`.
    pub fn journal_path(&self) -> PathBuf {
        self.data_dir.join("journal.db")
    }

    /// `data_dir/apply.lock`.
    pub fn lock_path(&self) -> PathBuf {
        self.data_dir.join("apply.lock")
    }
}

/// The current user's home directory.
pub fn home_dir() -> Result<PathBuf, PathsError> {
    directories::BaseDirs::new()
        .map(|dirs| dirs.home_dir().to_path_buf())
        .ok_or(PathsError::NoHome)
}

/// Paths dirust must never move, remove or write into.
#[derive(Debug, Clone)]
pub struct ProtectedPaths {
    /// Protected as the path itself (contents allowed): home and its ancestors.
    exact: Vec<PathBuf>,
    /// Protected with everything inside, checked before exemptions.
    always: Vec<PathBuf>,
    /// Allowed even when inside a system subtree.
    exempt: Vec<PathBuf>,
    /// Protected with everything inside: system dirs.
    subtrees: Vec<PathBuf>,
    /// Per-user app data (macOS `~/Library`, Windows `%APPDATA%`,
    /// `%LOCALAPPDATA%`): protected even inside home, except the temp dir.
    user_data: Vec<PathBuf>,
    /// Home itself (and its canonical form): a valid root or destination.
    homes: Vec<PathBuf>,
    /// The OS temp dir, as given and canonicalized.
    temps: Vec<PathBuf>,
    temp_dir: PathBuf,
}

#[cfg(unix)]
const UNIX_SYSTEM_DIRS: &[&str] = &[
    "/bin", "/boot", "/dev", "/etc", "/lib", "/lib32", "/lib64", "/proc", "/run", "/sbin", "/sys",
    "/usr", "/var",
];

#[cfg(target_os = "macos")]
const MACOS_SYSTEM_DIRS: &[&str] = &["/System", "/Library", "/private", "/Applications"];

#[cfg(unix)]
const UNIX_EXEMPT_DIRS: &[&str] = &["/run/media", "/var/folders", "/private/var/folders"];

impl ProtectedPaths {
    /// Build the protected set for `home` and dirust's own dirs.
    ///
    /// Home, the app dirs and the temp dir are also added in canonical form when
    /// they resolve to something else (e.g. `/home` -> `/var/home`), so checks on
    /// resolved paths agree with checks on textual ones.
    pub fn new(home: &Path, app: &AppDirs) -> ProtectedPaths {
        let mut homes = vec![home.to_path_buf()];
        push_canonical(&mut homes, home);

        let mut exact = Vec::new();
        for h in &homes {
            exact.extend(h.ancestors().map(Path::to_path_buf));
        }

        let mut always = Vec::new();
        for dir in [&app.config_dir, &app.data_dir] {
            always.push(dir.clone());
            push_canonical(&mut always, dir);
        }

        let raw_temp = std::env::temp_dir();
        let temp_dir = canonical(&raw_temp).unwrap_or_else(|_| raw_temp.clone());

        let temps = vec![raw_temp, temp_dir.clone()];
        let mut exempt = homes.clone();
        exempt.extend(temps.iter().cloned());
        #[cfg(unix)]
        exempt.extend(UNIX_EXEMPT_DIRS.iter().map(PathBuf::from));

        let mut subtrees: Vec<PathBuf> = Vec::new();
        #[cfg(unix)]
        subtrees.extend(UNIX_SYSTEM_DIRS.iter().map(PathBuf::from));
        #[cfg(target_os = "macos")]
        subtrees.extend(MACOS_SYSTEM_DIRS.iter().map(PathBuf::from));
        #[cfg(windows)]
        for key in [
            "SystemRoot",
            "ProgramFiles",
            "ProgramFiles(x86)",
            "ProgramData",
        ] {
            if let Some(dir) = std::env::var_os(key)
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
            {
                subtrees.push(dir);
            }
        }

        #[cfg_attr(not(any(target_os = "macos", windows)), allow(unused_mut))]
        let mut user_data: Vec<PathBuf> = Vec::new();
        #[cfg(target_os = "macos")]
        for h in &homes {
            user_data.push(h.join("Library"));
        }
        #[cfg(windows)]
        for key in ["APPDATA", "LOCALAPPDATA"] {
            if let Some(dir) = std::env::var_os(key)
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
            {
                push_canonical(&mut user_data, &dir);
                user_data.push(dir);
            }
        }

        ProtectedPaths {
            exact,
            always,
            exempt,
            subtrees,
            user_data,
            homes,
            temps,
            temp_dir,
        }
    }

    /// Whether `path` must not be touched.
    pub fn is_protected(&self, path: &Path) -> bool {
        if self.exact.iter().any(|p| same_path(path, p)) {
            return true;
        }
        self.is_protected_inside(path)
    }

    /// Whether `path` may not be used as a plan root or destination: like
    /// [`ProtectedPaths::is_protected`], except that home itself is allowed
    /// (its contents may be organized; home itself is never touched).
    pub fn is_protected_container(&self, path: &Path) -> bool {
        let home = self.homes.iter().any(|h| same_path(path, h));
        if !home && self.exact.iter().any(|p| same_path(path, p)) {
            return true;
        }
        self.is_protected_inside(path)
    }

    /// The subtree rules shared by both checks.
    fn is_protected_inside(&self, path: &Path) -> bool {
        if is_fs_root(path) || self.always.iter().any(|p| is_within(path, p)) {
            return true;
        }
        let in_temp = self.temps.iter().any(|t| is_within(path, t));
        if !in_temp && self.user_data.iter().any(|p| is_within(path, p)) {
            return true;
        }
        if self.exempt.iter().any(|p| is_within(path, p)) {
            return false;
        }
        self.subtrees.iter().any(|p| is_within(path, p))
    }

    /// Whether `path` is a folder many unrelated things share: home, anything
    /// above it, a system folder, or the temp dir itself. What lies directly
    /// in it says nothing about the folders below.
    pub(crate) fn is_shared_root(&self, path: &Path) -> bool {
        self.is_protected(path) || self.temps.iter().any(|t| same_path(path, t))
    }

    /// Canonicalized OS temp dir (for the temp-path rule).
    pub fn temp_dir(&self) -> &Path {
        &self.temp_dir
    }
}

/// Canonical form as validation sees it (no `\\?\` prefix on Windows disks),
/// so protected paths compare equal to resolved plan paths.
fn canonical(path: &Path) -> std::io::Result<PathBuf> {
    use crate::fsops::{FileSystem, RealFs};
    RealFs.canonicalize(path)
}

fn push_canonical(into: &mut Vec<PathBuf>, path: &Path) {
    if let Ok(canonical) = canonical(path)
        && !same_path(&canonical, path)
    {
        into.push(canonical);
    }
}

/// `/` or a drive/UNC root: only prefix and root components.
fn is_fs_root(path: &Path) -> bool {
    path.components()
        .all(|c| matches!(c, Component::Prefix(_) | Component::RootDir))
}

/// Absolute, with no `.` or `..` segments anywhere in the text.
pub fn check_normalized_absolute(path: &Path) -> Result<(), PathsError> {
    if !path.is_absolute() {
        return Err(PathsError::NotAbsolute(path.to_path_buf()));
    }
    // `Path::components` silently drops interior `.`, so inspect the raw text.
    let bytes = path.as_os_str().as_encoded_bytes();
    let has_dot_segment = bytes
        .split(|&b| b == b'/' || (cfg!(windows) && b == b'\\'))
        .any(|seg| seg == b"." || seg == b"..");
    if has_dot_segment {
        return Err(PathsError::NotNormalized(path.to_path_buf()));
    }
    Ok(())
}

/// Component-wise `child` is `parent` or inside it (never a string prefix).
pub fn is_within(child: &Path, parent: &Path) -> bool {
    let mut child_parts = child.components();
    for parent_part in parent.components() {
        match child_parts.next() {
            Some(child_part) if component_eq(child_part.as_os_str(), parent_part.as_os_str()) => {}
            _ => return false,
        }
    }
    true
}

/// Within `parent` and not equal to it.
pub fn is_strictly_within(child: &Path, parent: &Path) -> bool {
    is_within(child, parent) && !same_path(child, parent)
}

/// Equal component-wise, with the platform's case rule.
pub fn same_path(a: &Path, b: &Path) -> bool {
    is_within(a, b) && a.components().count() == b.components().count()
}

#[cfg(any(windows, target_os = "macos"))]
fn component_eq(a: &OsStr, b: &OsStr) -> bool {
    match (a.to_str(), b.to_str()) {
        (Some(a), Some(b)) => a == b || a.to_lowercase() == b.to_lowercase(),
        _ => a == b,
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
fn component_eq(a: &OsStr, b: &OsStr) -> bool {
    a == b
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn user_data_dirs_are_protected_except_the_temp_dir() {
        let app = AppDirs {
            config_dir: PathBuf::from("/home/ana/.config/dirust"),
            data_dir: PathBuf::from("/home/ana/.local/share/dirust"),
        };
        let mut p = ProtectedPaths::new(Path::new("/home/ana"), &app);
        p.user_data.push(PathBuf::from("/home/ana/Library"));
        let temp = p.temp_dir.clone();
        p.user_data.push(temp.clone());
        assert!(p.is_protected(Path::new("/home/ana/Library/Prefs/x.plist")));
        assert!(p.is_protected_container(Path::new("/home/ana/Library")));
        assert!(!p.is_protected(Path::new("/home/ana/Downloads/x")));
        assert!(
            !p.is_protected(&temp.join("x")),
            "the temp dir stays usable"
        );
        assert!(!p.is_protected_container(&temp.join("x")));
    }
}
