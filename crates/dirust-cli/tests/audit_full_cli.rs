#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Auditor, whole-product pass through the real binary (Unix).
#![cfg(unix)]

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use common::{Env, json};

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o7777
}

/// A private folder that `-R` empties and removes must come back private.
#[test]
fn undo_restores_the_permissions_of_a_removed_folder() {
    let env = Env::new();
    env.file("private/letter.pdf", b"secret");
    let private = env.src.join("private");
    fs::set_permissions(&private, fs::Permissions::from_mode(0o700)).unwrap();
    let src = env.src.to_string_lossy().into_owned();

    let (code, v) = json(env.cmd().args(["organize", &src, "-R", "--yes", "--json"]));
    assert_eq!(code, 0, "{v}");
    assert!(!private.exists(), "the test needs the folder removed");
    let (code, v) = json(env.cmd().args(["undo", "--yes", "--json"]));
    assert_eq!(code, 0, "{v}");

    assert!(private.join("letter.pdf").exists());
    assert_eq!(
        format!("{:o}", mode(&private)),
        "700",
        "undo reports success but opened a private folder to everyone"
    );
}

/// Path below `root` → content, folders as `None`.
fn tree(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    let mut out = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            let rel = path.strip_prefix(root).unwrap().to_path_buf();
            if path.is_dir() {
                out.insert(rel, None);
                stack.push(path);
            } else {
                out.insert(rel, Some(fs::read(&path).unwrap()));
            }
        }
    }
    out
}

/// `kill -9` at different moments of an apply, then `undo`: same tree.
#[test]
fn killed_apply_then_undo_restores_the_tree() {
    for wait_ms in [5, 15, 30, 60, 100] {
        let env = Env::new();
        for i in 0..120 {
            let ext = ["pdf", "jpg", "zip"][i % 3];
            env.file(&format!("s{}/f{i}.{ext}", i % 5), format!("{i}").as_bytes());
        }
        let before = tree(&env.src);
        let mut child = Command::new(env!("CARGO_BIN_EXE_dirust"))
            .args(["organize", "-R", "--yes", "--json"])
            .arg(&env.src)
            .env("DIRUST_DATA_DIR", env.data_dir())
            .env("DIRUST_CONFIG_DIR", env.config_dir())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        std::thread::sleep(Duration::from_millis(wait_ms));
        child.kill().unwrap();
        child.wait().unwrap();

        let (code, v) = json(env.cmd().args(["undo", "--yes", "--json"]));
        assert!(
            code == 0 || v["error"]["code"] == "nothing_to_undo",
            "killed after {wait_ms} ms: {v}"
        );
        assert_eq!(tree(&env.src), before, "killed after {wait_ms} ms");
    }
}
