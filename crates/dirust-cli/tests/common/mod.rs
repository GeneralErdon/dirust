//! Shared helpers for the M2 CLI tests.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use assert_cmd::Command;
use dirust_core::fsops::{FileSystem, RealFs};
use serde_json::Value;

/// Temp base with `src/`, a data dir and a config dir.
pub struct Env {
    _dir: tempfile::TempDir,
    pub base: PathBuf,
    pub src: PathBuf,
}

impl Env {
    pub fn new() -> Env {
        let dir = tempfile::tempdir().unwrap();
        let base = RealFs.canonicalize(dir.path()).unwrap();
        let src = base.join("src");
        fs::create_dir(&src).unwrap();
        fs::create_dir(base.join("cfg")).unwrap();
        Env {
            _dir: dir,
            base,
            src,
        }
    }

    pub fn config_dir(&self) -> PathBuf {
        self.base.join("cfg")
    }

    pub fn data_dir(&self) -> PathBuf {
        self.base.join("data")
    }

    pub fn write_config(&self, text: &str) {
        fs::write(self.config_dir().join("config.toml"), text).unwrap();
    }

    /// `dirust` with the temp dirs and an empty piped stdin (never a terminal).
    pub fn cmd(&self) -> Command {
        let mut cmd = Command::cargo_bin("dirust").unwrap();
        cmd.env("DIRUST_DATA_DIR", self.data_dir())
            .env("DIRUST_CONFIG_DIR", self.config_dir())
            .write_stdin("")
            .timeout(Duration::from_secs(30));
        cmd
    }

    /// An old file under `src`.
    pub fn file(&self, rel: &str, content: &[u8]) -> PathBuf {
        let path = self.src.join(rel);
        old_file(&path, content);
        path
    }
}

/// Write `content`, creating parents, with an mtime one hour ago.
pub fn old_file(path: &Path, content: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_secs(3600))
        .unwrap();
}

/// Run; return (exit code, stdout as exactly one JSON document).
pub fn json(cmd: &mut Command) -> (i32, Value) {
    let out = cmd.output().unwrap();
    let code = out.status.code().unwrap();
    let value: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "stdout is not one JSON document ({e}): {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    });
    (code, value)
}
