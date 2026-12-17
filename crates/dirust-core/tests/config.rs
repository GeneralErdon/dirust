#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::PathBuf;

use dirust_core::config::{CONFIG_KEYS, Config, ConfigError, config_path, get, load, set};
use dirust_core::names::FolderLanguage;
use dirust_core::paths::AppDirs;

fn temp() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    (dir, path)
}

#[test]
fn missing_file_gives_defaults() {
    let (_d, path) = temp();
    let config = load(&path).unwrap();
    assert_eq!(config, Config::default());
    assert_eq!(config.default_template, "by-type");
    assert_eq!(config.min_age_secs, 60);
    assert_eq!(config.list_threshold, 50);
    assert!(!config.auto_approve);
    assert_eq!(config.folder_language, FolderLanguage::En);
    assert_eq!(config.exclude, [".git", "node_modules"]);
    assert_eq!(config.default_dest, None);
}

#[test]
fn unknown_key_is_an_error() {
    let (_d, path) = temp();
    fs::write(&path, "colour = true\n").unwrap();
    assert!(matches!(load(&path), Err(ConfigError::UnknownKey { key }) if key == "colour"));
}

#[test]
fn wrong_type_is_invalid() {
    let (_d, path) = temp();
    for text in [
        "auto_approve = \"yes\"",
        "folder_language = \"fr\"",
        "default_dest = \"rel/path\"",
        "list_threshold = -1",
        "exclude = [\"[a\"]",
        "default_template = \"\"",
    ] {
        fs::write(&path, text).unwrap();
        let key = text.split(' ').next().unwrap();
        match load(&path) {
            Err(ConfigError::Invalid { key: k, .. }) => assert_eq!(k, key, "{text}"),
            other => panic!("{text}: {other:?}"),
        }
    }
    fs::write(&path, "auto_approve = ").unwrap();
    assert!(matches!(load(&path), Err(ConfigError::Syntax { .. })));
}

#[test]
fn values_load() {
    let (dir, path) = temp();
    let dest = dir.path().join("out");
    fs::create_dir(&dest).unwrap();
    let text = format!(
        "auto_approve = true\nfolder_language = \"es\"\ndefault_dest = {:?}\nmin_age_secs = 0\n",
        dest.to_str().unwrap()
    );
    fs::write(&path, text).unwrap();
    let config = load(&path).unwrap();
    assert!(config.auto_approve);
    assert_eq!(config.folder_language, FolderLanguage::Es);
    assert_eq!(config.default_dest, Some(dest));
    assert_eq!(config.min_age_secs, 0);
    fs::write(&path, "default_dest = \"\"\n").unwrap();
    assert_eq!(load(&path).unwrap().default_dest, None);
}

#[test]
fn get_returns_json_values() {
    let config = Config::default();
    assert_eq!(
        get(&config, "list_threshold").unwrap(),
        serde_json::json!(50)
    );
    assert_eq!(
        get(&config, "folder_language").unwrap(),
        serde_json::json!("en")
    );
    assert_eq!(get(&config, "default_dest").unwrap(), serde_json::json!(""));
    assert!(matches!(
        get(&config, "nope"),
        Err(ConfigError::UnknownKey { .. })
    ));
    for key in CONFIG_KEYS {
        assert!(get(&config, key).is_ok(), "{key}");
    }
}

#[test]
fn set_preserves_comments_and_validates() {
    let (_d, path) = temp();
    fs::write(&path, "# mine\nlist_threshold = 10\n").unwrap();
    let config = set(&path, "folder_language", "es").unwrap();
    assert_eq!(config.folder_language, FolderLanguage::Es);
    let text = fs::read_to_string(&path).unwrap();
    assert!(text.contains("# mine"), "{text}");
    assert!(text.contains("list_threshold = 10"), "{text}");
    assert_eq!(load(&path).unwrap().folder_language, FolderLanguage::Es);

    let before = fs::read(&path).unwrap();
    assert!(matches!(
        set(&path, "list_threshold", "abc"),
        Err(ConfigError::Invalid { .. })
    ));
    assert!(matches!(
        set(&path, "nope", "1"),
        Err(ConfigError::UnknownKey { .. })
    ));
    assert_eq!(fs::read(&path).unwrap(), before);
}

#[test]
fn set_creates_missing_file_and_parent() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a/b/config.toml");
    set(&path, "min_age_secs", "5").unwrap();
    assert_eq!(load(&path).unwrap().min_age_secs, 5);
}

#[test]
fn set_exclude_parses_list() {
    let (_d, path) = temp();
    let config = set(&path, "exclude", ".git, target ,node_modules").unwrap();
    assert_eq!(config.exclude, [".git", "target", "node_modules"]);
    assert_eq!(
        load(&path).unwrap().exclude,
        [".git", "target", "node_modules"]
    );
    assert!(set(&path, "exclude", "").unwrap().exclude.is_empty());
}

#[test]
fn set_default_dest_requires_absolute_or_empty() {
    let (dir, path) = temp();
    assert!(matches!(
        set(&path, "default_dest", "relative"),
        Err(ConfigError::Invalid { .. })
    ));
    let abs = dir.path().to_str().unwrap();
    assert_eq!(
        set(&path, "default_dest", abs).unwrap().default_dest,
        Some(PathBuf::from(abs))
    );
    assert_eq!(set(&path, "default_dest", "").unwrap().default_dest, None);
}

#[cfg(unix)]
#[test]
fn set_through_symlink_keeps_link() {
    let (dir, path) = temp();
    let real = dir.path().join("real");
    fs::create_dir(&real).unwrap();
    fs::write(real.join("config.toml"), "# dotfiles\n").unwrap();
    std::os::unix::fs::symlink(real.join("config.toml"), &path).unwrap();
    set(&path, "list_threshold", "7").unwrap();
    assert!(path.symlink_metadata().unwrap().file_type().is_symlink());
    let text = fs::read_to_string(real.join("config.toml")).unwrap();
    assert!(
        text.contains("list_threshold = 7") && text.contains("# dotfiles"),
        "{text}"
    );
}

#[test]
fn config_path_is_a_directory_errors() {
    let dir = tempfile::tempdir().unwrap();
    assert!(matches!(load(dir.path()), Err(ConfigError::Io { .. })));
}

#[test]
fn config_path_lives_in_config_dir() {
    let dirs = AppDirs {
        config_dir: PathBuf::from("/c"),
        data_dir: PathBuf::from("/d"),
    };
    assert_eq!(config_path(&dirs), PathBuf::from("/c/config.toml"));
}
