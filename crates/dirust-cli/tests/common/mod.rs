//! Shared helpers for the M2 CLI tests.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use std::process::{Command as StdCommand, Stdio};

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

// ------------------------------------------------ interactive (PTY)

const BIN: &str = env!("CARGO_BIN_EXE_dirust");

const PTY_DRIVER: &str = r#"
import json, os, pty, select, subprocess, sys, time
args = json.loads(sys.argv[1])
answer = sys.argv[2]
master, slave = pty.openpty()
p = subprocess.Popen(args, stdin=slave, stdout=slave, stderr=slave, close_fds=True)
os.close(slave)
out = b""
answered = False
deadline = time.time() + 20
timeout = False
while True:
    if time.time() > deadline:
        p.kill(); timeout = True; break
    r, _, _ = select.select([master], [], [], 0.05)
    if r:
        try:
            data = os.read(master, 4096)
        except OSError:
            data = b""
        if data:
            out += data
            if not answered and b"[y/N]" in out and answer != "NONE":
                os.write(master, answer.encode()); answered = True
            continue
    if p.poll() is not None:
        try:
            while True:
                r, _, _ = select.select([master], [], [], 0.05)
                if not r: break
                data = os.read(master, 4096)
                if not data: break
                out += data
        except OSError:
            pass
        break
code = p.wait()
print(json.dumps({"code": None if timeout else code, "out": out.decode("utf-8", "replace"), "prompted": b"[y/N]" in out}))
"#;

pub struct PtyRun {
    pub code: Option<i32>,
    pub out: String,
    pub prompted: bool,
}

/// Run `dirust args…` in a pseudo-terminal; answer `answer` at the first
/// `[y/N]` (`NONE`: never answer). `None` when python3/pty is unavailable.
pub fn pty_run(env: &Env, args: &[&str], answer: &str) -> Option<PtyRun> {
    let mut argv = vec![BIN.to_owned()];
    argv.extend(args.iter().map(|s| (*s).to_owned()));
    let out = StdCommand::new("python3")
        .args([
            "-I",
            "-c",
            PTY_DRIVER,
            &serde_json::to_string(&argv).unwrap(),
            answer,
        ])
        .env("DIRUST_DATA_DIR", env.data_dir())
        .env("DIRUST_CONFIG_DIR", env.config_dir())
        .stdin(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        eprintln!(
            "PTY driver failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        return None;
    }
    let v: Value = serde_json::from_slice(&out.stdout).ok()?;
    Some(PtyRun {
        code: v["code"].as_i64().map(|c| i32::try_from(c).unwrap()),
        out: v["out"].as_str().unwrap_or_default().to_owned(),
        prompted: v["prompted"].as_bool().unwrap_or(false),
    })
}

/// Unwrap a [`pty_run`] result, or skip the test when no PTY tool is
/// available. Under CI (`CI` set) a missing tool is a failure, except on
/// Windows, which has no `pty` module.
#[allow(unused_macros)]
macro_rules! pty_or_skip {
    ($e:expr) => {
        match $e {
            Some(r) => r,
            None => {
                assert!(
                    cfg!(not(unix)) || std::env::var_os("CI").is_none(),
                    "no PTY tool (python3 pty) available under CI"
                );
                eprintln!("no PTY tool (python3 pty) available: interactive test skipped");
                return;
            }
        }
    };
}
#[allow(unused_imports)]
pub(crate) use pty_or_skip;
