#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::ffi::OsString;
use std::path::Path;

use dirust_core::paths::{
    AppDirs, PathsError, ProtectedPaths, check_normalized_absolute, is_strictly_within, is_within,
};

#[cfg(unix)]
fn fake(home: &str) -> ProtectedPaths {
    let app = AppDirs {
        config_dir: std::path::PathBuf::from(format!("{home}/.config/dirust")),
        data_dir: std::path::PathBuf::from(format!("{home}/.local/share/dirust")),
    };
    ProtectedPaths::new(Path::new(home), &app)
}

#[cfg(unix)]
#[test]
fn root_home_and_ancestors_are_protected() {
    let p = fake("/home/ana");
    for path in ["/", "/home", "/home/ana", "/home/ana/"] {
        assert!(p.is_protected(Path::new(path)), "{path}");
    }
}

#[cfg(unix)]
#[test]
fn home_ancestors_are_not_valid_roots_or_destinations_but_home_is() {
    // Final review: spec §5.5 protects home's ancestors; only home itself
    // may be a root or destination.
    let p = fake("/home/ana");
    for path in ["/", "/home"] {
        assert!(p.is_protected_container(Path::new(path)), "{path}");
    }
    for path in ["/home/ana", "/home/ana/Downloads"] {
        assert!(!p.is_protected_container(Path::new(path)), "{path}");
    }
}

#[cfg(target_os = "macos")]
#[test]
fn macos_library_in_home_is_protected() {
    let p = fake("/Users/ana");
    let lib = Path::new("/Users/ana/Library/Keychains/login.keychain-db");
    assert!(p.is_protected(lib));
    assert!(p.is_protected_container(Path::new("/Users/ana/Library")));
    assert!(!p.is_protected(Path::new("/Users/ana/Libraryx/a")));
}

#[cfg(windows)]
#[test]
fn windows_appdata_is_protected_but_temp_is_not() {
    let home = std::env::var_os("USERPROFILE")
        .map(std::path::PathBuf::from)
        .unwrap();
    let app = AppDirs {
        config_dir: home.join("cfg-test"),
        data_dir: home.join("data-test"),
    };
    let p = ProtectedPaths::new(&home, &app);
    for key in ["APPDATA", "LOCALAPPDATA"] {
        let dir = std::path::PathBuf::from(std::env::var_os(key).unwrap());
        assert!(
            p.is_protected(&dir.join("Some App").join("db.sqlite")),
            "{key}"
        );
    }
    assert!(!p.is_protected(&p.temp_dir().join("x")));
}

#[cfg(unix)]
#[test]
fn files_inside_home_are_not_protected() {
    let p = fake("/home/ana");
    assert!(!p.is_protected(Path::new("/home/ana/Downloads/a.pdf")));
    assert!(!p.is_protected(Path::new("/home/ana/Downloads")));
}

#[cfg(unix)]
#[test]
fn system_subtrees_are_protected() {
    let p = fake("/home/ana");
    assert!(p.is_protected(Path::new("/etc/passwd")));
    assert!(p.is_protected(Path::new("/usr/bin/ls")));
    assert!(p.is_protected(Path::new("/etc")));
    assert!(!p.is_protected(Path::new("/etcetera/x")));
}

#[cfg(unix)]
#[test]
fn home_under_var_is_not_protected() {
    let p = fake("/var/home/ana");
    assert!(!p.is_protected(Path::new("/var/home/ana/Downloads/x")));
    assert!(p.is_protected(Path::new("/var/lib/x")));
    assert!(p.is_protected(Path::new("/var/home/ana")));
    assert!(p.is_protected(Path::new("/var/home")));
}

#[cfg(unix)]
#[test]
fn removable_media_and_macos_tempdirs_are_allowed() {
    let p = fake("/home/ana");
    assert!(!p.is_protected(Path::new("/run/media/ana/USB/x")));
    assert!(!p.is_protected(Path::new("/var/folders/ab/T/x")));
    assert!(!p.is_protected(Path::new("/private/var/folders/ab/T/x")));
    assert!(p.is_protected(Path::new("/run/user/1000/x")));
}

#[test]
fn os_temp_dir_contents_are_allowed() {
    let home = std::env::temp_dir().join("dirust-fake-home");
    let app = AppDirs {
        config_dir: home.join("cfg"),
        data_dir: home.join("data"),
    };
    let p = ProtectedPaths::new(&home, &app);
    assert!(!p.is_protected(&p.temp_dir().join("x").join("y.txt")));
}

#[cfg(any(windows, target_os = "macos"))]
#[test]
fn case_insensitive_platforms_fold_case() {
    assert!(is_within(
        Path::new("/Users/Ana/Docs/x"),
        Path::new("/users/ana/docs")
    ));
}

#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn case_sensitive_platforms_do_not_fold_case() {
    assert!(!is_within(
        Path::new("/home/Ana/Docs/x"),
        Path::new("/home/ana/docs")
    ));
}

#[cfg(unix)]
#[test]
fn app_dirs_are_protected() {
    let p = fake("/home/ana");
    assert!(p.is_protected(Path::new("/home/ana/.local/share/dirust/journal.db")));
    assert!(p.is_protected(Path::new("/home/ana/.local/share/dirust")));
    assert!(p.is_protected(Path::new("/home/ana/.config/dirust/templates/x.toml")));
    assert!(!p.is_protected(Path::new("/home/ana/.local/share/other")));
}

#[test]
fn is_within_is_component_wise() {
    assert!(!is_within(
        Path::new("/a/Downloads2/x"),
        Path::new("/a/Downloads")
    ));
    assert!(is_within(
        Path::new("/a/Downloads/x"),
        Path::new("/a/Downloads")
    ));
    assert!(is_within(
        Path::new("/a/Downloads"),
        Path::new("/a/Downloads")
    ));
    assert!(!is_strictly_within(
        Path::new("/a/Downloads"),
        Path::new("/a/Downloads")
    ));
    assert!(is_strictly_within(
        Path::new("/a/Downloads/x"),
        Path::new("/a/Downloads/")
    ));
    assert!(!is_within(Path::new("/a"), Path::new("/a/Downloads")));
}

#[cfg(unix)]
#[test]
fn normalization_rejects_relative_and_dotdot() {
    assert!(matches!(
        check_normalized_absolute(Path::new("a/b")),
        Err(PathsError::NotAbsolute(_))
    ));
    assert!(matches!(
        check_normalized_absolute(Path::new("/a/../b")),
        Err(PathsError::NotNormalized(_))
    ));
    assert!(matches!(
        check_normalized_absolute(Path::new("/a/./b")),
        Err(PathsError::NotNormalized(_))
    ));
    assert!(matches!(
        check_normalized_absolute(Path::new("/a/b/..")),
        Err(PathsError::NotNormalized(_))
    ));
    assert!(check_normalized_absolute(Path::new("/a/b")).is_ok());
    assert!(check_normalized_absolute(Path::new("/a/..b/c.")).is_ok());
}

#[cfg(windows)]
#[test]
fn normalization_rejects_relative_and_dotdot_windows() {
    assert!(matches!(
        check_normalized_absolute(Path::new(r"a\b")),
        Err(PathsError::NotAbsolute(_))
    ));
    assert!(matches!(
        check_normalized_absolute(Path::new(r"C:\a\..\b")),
        Err(PathsError::NotNormalized(_))
    ));
    assert!(matches!(
        check_normalized_absolute(Path::new(r"C:\a/./b")),
        Err(PathsError::NotNormalized(_))
    ));
    assert!(check_normalized_absolute(Path::new(r"C:\a\b")).is_ok());
}

#[test]
fn env_override_must_be_absolute() {
    let defaults = AppDirs::discover_from(|_| None).unwrap();
    assert!(defaults.data_dir.is_absolute());

    let relative = AppDirs::discover_from(|key| {
        (key == "DIRUST_DATA_DIR").then(|| OsString::from("relative/dir"))
    })
    .unwrap();
    assert_eq!(relative.data_dir, defaults.data_dir);

    let abs = std::env::temp_dir().join("dirust-data");
    let abs_os = abs.clone().into_os_string();
    let overridden =
        AppDirs::discover_from(|key| (key == "DIRUST_DATA_DIR").then(|| abs_os.clone())).unwrap();
    assert_eq!(overridden.data_dir, abs);
    assert_eq!(overridden.config_dir, defaults.config_dir);
    assert_eq!(overridden.journal_path(), abs.join("journal.db"));
    assert_eq!(overridden.lock_path(), abs.join("apply.lock"));
}
