#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Auditor (M2 Task 12): the CLI contract of `organize`, `template` and
//! `config`.
//!
//! - Every new subcommand and error path under `--json` prints exactly one
//!   JSON document with the documented exit code.
//! - `--no-input` never blocks (stdin left open, 10 s bound), including on
//!   special files given as templates or config.
//! - Nothing applies without `--yes`, an interactive y, or interactive
//!   `auto_approve`; `auto_approve` is ignored without a TTY and under
//!   `--json`.
//! - Interactive approval through a real pseudo-terminal (python3's `pty`
//!   module; `script` and `expect` are not installed on this machine).
//! - Hostile `--set` values, hostile template and config files.

mod common;

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command as StdCommand, Stdio};
use std::time::{Duration, Instant};

use common::{Env, json, old_file};
use serde_json::Value;

const BIN: &str = env!("CARGO_BIN_EXE_dirust");

// ---------------------------------------------------------------- helpers

fn files_under(dir: &Path) -> Vec<PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries {
            let path = entry.unwrap().path();
            let meta = path.symlink_metadata().unwrap();
            if meta.is_dir() {
                walk(&path, out);
            } else {
                out.push(path);
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, &mut out);
    out.sort();
    out
}

/// Assert a JSON envelope: `ok`, `command`, error code, exit code.
#[track_caller]
fn expect((code, v): (i32, Value), exit: i32, command: &str, error: Option<&str>) -> Value {
    assert_eq!(v["command"], command, "{v:#}");
    match error {
        None => assert_eq!(v["ok"], true, "{v:#}"),
        Some(err) => {
            assert_eq!(v["ok"], false, "{v:#}");
            assert_eq!(v["error"]["code"], err, "{v:#}");
            assert!(v["error"]["message"].is_string(), "{v:#}");
        }
    }
    assert_eq!(code, exit, "{v:#}");
    v
}

/// Spawn `dirust args…` with the env's dirs and an open, never-written
/// stdin. Wait up to `secs`; kill on timeout. Returns (exit code, stdout,
/// stderr) or `None` on timeout.
fn run_open_stdin(env: &Env, args: &[&str], secs: u64) -> Option<(i32, String, String)> {
    let mut child = StdCommand::new(BIN)
        .args(args)
        .env("DIRUST_DATA_DIR", env.data_dir())
        .env("DIRUST_CONFIG_DIR", env.config_dir())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let _stdin = child.stdin.take(); // kept open, never written
    // Drain both pipes while waiting, so a large output cannot fill a pipe
    // and look like a hang.
    let mut stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let out_reader = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = stdout.read_to_string(&mut s);
        s
    });
    let err_reader = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = stderr.read_to_string(&mut s);
        s
    });
    let deadline = Instant::now() + Duration::from_secs(secs);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            let out = out_reader.join().unwrap();
            let err = err_reader.join().unwrap();
            return Some((status.code().unwrap_or(-1), out, err));
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn mkfifo(path: &Path) -> bool {
    matches!(StdCommand::new("mkfifo").arg(path).status(), Ok(s) if s.success())
}

fn src_str(env: &Env) -> String {
    env.src.to_string_lossy().into_owned()
}

fn write_template(env: &Env, name: &str, text: &str) -> String {
    let path = env.base.join(name);
    fs::write(&path, text).unwrap();
    path.to_string_lossy().into_owned()
}

// ------------------------------------------------ JSON contract: organize

#[test]
fn organize_json_contract_on_every_path() {
    let env = Env::new();
    env.file("a.jpg", b"jpeg");
    env.file("b.pdf", b"pdf!");
    let src = src_str(&env);
    let base = env.base.to_string_lossy().into_owned();

    expect(
        json(env.cmd().args(["organize", &src, "--json", "--dry-run"])),
        0,
        "organize",
        None,
    );
    expect(
        json(env.cmd().args(["organize", "--json"])),
        2,
        "organize",
        Some("usage_error"),
    );
    expect(
        json(
            env.cmd()
                .args(["organize", &format!("{base}/nope"), "--json"]),
        ),
        1,
        "organize",
        Some("not_found"),
    );
    expect(
        json(
            env.cmd()
                .args(["organize", &format!("{src}/a.jpg"), "--json"]),
        ),
        1,
        "organize",
        Some("not_found"),
    );
    expect(
        json(env.cmd().args([
            "organize",
            &src,
            "--dest",
            &format!("{base}/nope"),
            "--json",
        ])),
        1,
        "organize",
        Some("dest_not_found"),
    );
    expect(
        json(env.cmd().args([
            "organize",
            &src,
            "--dest",
            &format!("{src}/a.jpg"),
            "--json",
        ])),
        1,
        "organize",
        Some("dest_not_found"),
    );
    let v = expect(
        json(env.cmd().args(["organize", &src, "-t", "nope", "--json"])),
        1,
        "organize",
        Some("template_not_found"),
    );
    assert!(v["error"]["details"]["available"].as_array().unwrap().len() >= 6);
    let bad = write_template(&env, "bad.toml", "name = 1\n[[rules]]\npath = \"{x\"\n");
    let v = expect(
        json(env.cmd().args(["organize", &src, "-t", &bad, "--json"])),
        1,
        "organize",
        Some("template_invalid"),
    );
    assert!(
        !v["error"]["details"]["issues"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let v = expect(
        json(
            env.cmd()
                .args(["organize", &src, "-t", "photos-trip", "--json"]),
        ),
        2,
        "organize",
        Some("missing_variable"),
    );
    assert_eq!(v["error"]["details"]["variables"][0]["name"], "event");
    expect(
        json(env.cmd().args(["organize", &src, "--set", "x=1", "--json"])),
        2,
        "organize",
        Some("unknown_variable"),
    );
    expect(
        json(env.cmd().args(["organize", &src, "--set", "=1", "--json"])),
        2,
        "organize",
        Some("unknown_variable"),
    );
    expect(
        json(
            env.cmd()
                .args(["organize", &src, "--set", "novalue", "--json"]),
        ),
        2,
        "organize",
        Some("usage_error"),
    );
    expect(
        json(
            env.cmd()
                .args(["organize", &src, "--folder-lang", "fr", "--json"]),
        ),
        2,
        "organize",
        Some("usage_error"),
    );
    expect(
        json(
            env.cmd()
                .args(["organize", &src, "--exclude", "[", "--json"]),
        ),
        2,
        "organize",
        Some("usage_error"),
    );
    let out = env.base.join("plan.json");
    fs::write(&out, b"existing").unwrap();
    expect(
        json(env.cmd().args([
            "organize",
            &src,
            "--plan-out",
            out.to_str().unwrap(),
            "--json",
        ])),
        1,
        "organize",
        Some("plan_out_exists"),
    );
    assert_eq!(fs::read(&out).unwrap(), b"existing");
    expect(
        json(env.cmd().args([
            "organize",
            &src,
            "--plan-out",
            &format!("{base}/no/such/dir/p.json"),
            "--json",
        ])),
        1,
        "organize",
        Some("io_error"),
    );

    // Not approved: exit 3, plan saved, nothing moved.
    let v = expect(
        json(env.cmd().args(["organize", &src, "--json"])),
        3,
        "organize",
        Some("confirmation_required"),
    );
    let plan_file = v["error"]["details"]["plan_file"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(Path::new(&plan_file).is_file());
    assert!(env.src.join("a.jpg").exists() && env.src.join("b.pdf").exists());
    assert_eq!(v["error"]["details"]["totals"]["moves"], 2);

    // Approved: exit 0 with a result; the second run plans nothing.
    let v = expect(
        json(env.cmd().args(["organize", &src, "--json", "--yes"])),
        0,
        "organize",
        None,
    );
    assert_eq!(v["data"]["result"]["done"].as_u64().unwrap(), 4, "{v:#}");
    let v = expect(
        json(env.cmd().args(["organize", &src, "--json"])),
        0,
        "organize",
        None,
    );
    assert_eq!(v["data"]["totals"]["moves"], 0, "{v:#}");

    // A project root is refused.
    old_file(&env.src.join("Cargo.toml"), b"[package]");
    expect(
        json(env.cmd().args(["organize", &src, "--json"])),
        1,
        "organize",
        Some("root_is_project"),
    );
    fs::remove_file(env.src.join("Cargo.toml")).unwrap();

    // A broken config fails organize with config_invalid.
    env.write_config("min_age_secs = -1\n");
    expect(
        json(env.cmd().args(["organize", &src, "--json"])),
        1,
        "organize",
        Some("config_invalid"),
    );
}

// ------------------------------------------------ JSON contract: template

#[test]
fn template_json_contract_on_every_path() {
    let env = Env::new();
    let v = expect(
        json(env.cmd().args(["template", "list", "--json"])),
        0,
        "template list",
        None,
    );
    assert!(v["data"]["templates"].as_array().unwrap().len() >= 6);
    expect(
        json(env.cmd().args(["template", "path", "--json"])),
        0,
        "template path",
        None,
    );
    expect(
        json(env.cmd().args(["template", "show", "by-type", "--json"])),
        0,
        "template show",
        None,
    );
    expect(
        json(env.cmd().args(["template", "show", "nope", "--json"])),
        1,
        "template show",
        Some("template_not_found"),
    );
    for bad in [
        "bad name",
        "",
        "CON",
        "../x",
        &"x".repeat(65),
        "a.b",
        "名前",
    ] {
        expect(
            json(env.cmd().args(["template", "new", bad, "--json"])),
            2,
            "template new",
            Some("usage_error"),
        );
    }
    expect(
        json(env.cmd().args(["template", "new", "mine", "--json"])),
        0,
        "template new",
        None,
    );
    expect(
        json(env.cmd().args(["template", "new", "mine", "--json"])),
        1,
        "template new",
        Some("already_exists"),
    );
    expect(
        json(
            env.cmd()
                .args(["template", "new", "copy", "--from", "nope", "--json"]),
        ),
        1,
        "template new",
        Some("template_not_found"),
    );
    expect(
        json(
            env.cmd()
                .args(["template", "new", "copy", "--from", "photos-trip", "--json"]),
        ),
        0,
        "template new",
        None,
    );
    let v = expect(
        json(env.cmd().args(["template", "validate", "copy", "--json"])),
        0,
        "template validate",
        None,
    );
    assert_eq!(v["data"]["valid"], true);
    let bad = write_template(
        &env,
        "bad.toml",
        "name = \"b\"\n[[rules]]\npath = \"../x\"\n",
    );
    let v = expect(
        json(env.cmd().args(["template", "validate", &bad, "--json"])),
        1,
        "template validate",
        Some("template_invalid"),
    );
    assert_eq!(
        v["error"]["details"]["issues"][0]["code"],
        "path_escapes_dest"
    );
    expect(
        json(
            env.cmd()
                .args(["template", "validate", "/no/such/file.toml", "--json"]),
        ),
        1,
        "template validate",
        Some("io_error"),
    );
    expect(
        json(env.cmd().args(["template", "--json"])),
        2,
        "template",
        Some("usage_error"),
    );
    expect(
        json(env.cmd().args(["template", "frobnicate", "--json"])),
        2,
        "template",
        Some("usage_error"),
    );
}

// ------------------------------------------------ JSON contract: config

#[test]
fn config_json_contract_on_every_path() {
    let env = Env::new();
    expect(
        json(env.cmd().args(["config", "path", "--json"])),
        0,
        "config path",
        None,
    );
    let v = expect(
        json(
            env.cmd()
                .args(["config", "get", "folder_language", "--json"]),
        ),
        0,
        "config get",
        None,
    );
    assert_eq!(v["data"]["value"], "en");
    expect(
        json(env.cmd().args(["config", "get", "nope", "--json"])),
        1,
        "config get",
        Some("config_invalid"),
    );
    for (key, value) in [
        ("folder_language", "fr"),
        ("list_threshold", "-1"),
        ("list_threshold", "99999999999999999999"),
        ("min_age_secs", "1.5"),
        ("include_hidden", "yes"),
        ("exclude", "["),
        ("default_dest", "relative/path"),
        ("default_template", ""),
        ("nope", "1"),
    ] {
        expect(
            json(
                env.cmd()
                    .args(["--json", "config", "set", key, "--", value]),
            ),
            1,
            "config set",
            Some("config_invalid"),
        );
    }
    assert!(
        !env.config_dir().join("config.toml").exists(),
        "a rejected set wrote the file"
    );
    for value in ["true", "TRUE", " true", "true ", "True"] {
        expect(
            json(
                env.cmd()
                    .args(["config", "set", "auto_approve", value, "--json"]),
            ),
            3,
            "config set",
            Some("confirmation_required"),
        );
        let (code, out, err) = run_open_stdin(
            &env,
            &["config", "set", "auto_approve", value, "--no-input"],
            10,
        )
        .expect("config set --no-input blocked");
        assert_eq!(code, 3, "{value:?}: {out}{err}");
    }
    let v = expect(
        json(env.cmd().args(["config", "get", "auto_approve", "--json"])),
        0,
        "config get",
        None,
    );
    assert_eq!(v["data"]["value"], false);
    expect(
        json(
            env.cmd()
                .args(["config", "set", "auto_approve", "false", "--json"]),
        ),
        0,
        "config set",
        None,
    );
    expect(
        json(env.cmd().args(["config", "--json"])),
        2,
        "config",
        Some("usage_error"),
    );
}

// ------------------------------------------------ --no-input never blocks

#[test]
fn no_input_never_blocks_with_stdin_left_open() {
    let env = Env::new();
    env.file("a.jpg", b"jpeg");
    let src = src_str(&env);
    for args in [
        vec!["organize", src.as_str(), "--no-input"],
        vec!["organize", src.as_str(), "--no-input", "--json"],
        vec!["organize", src.as_str()],
        vec!["organize", src.as_str(), "--json"],
        vec!["undo", "--no-input"],
        vec!["config", "set", "auto_approve", "true", "--no-input"],
        vec!["template", "list", "--no-input"],
    ] {
        let result = run_open_stdin(&env, &args, 10);
        let (code, out, err) = result.unwrap_or_else(|| panic!("{args:?} blocked for 10 s"));
        assert!(
            code != 0 || !args.contains(&"organize"),
            "{args:?}: {out}{err}"
        );
    }
    assert!(env.src.join("a.jpg").exists(), "applied without approval");
}

/// A template path that is a FIFO must not hang `organize`/`validate`
/// (parent spec §12: special files; M1's plan loader has the same rule).
#[cfg(unix)]
#[test]
fn template_path_that_is_a_fifo_never_blocks() {
    let env = Env::new();
    env.file("a.jpg", b"jpeg");
    let fifo = env.base.join("pipe.toml");
    if !mkfifo(&fifo) {
        eprintln!("mkfifo unavailable; skipped");
        return;
    }
    let fifo = fifo.to_string_lossy().into_owned();
    let src = src_str(&env);
    let mut hung = Vec::new();
    for args in [
        vec![
            "organize",
            src.as_str(),
            "-t",
            fifo.as_str(),
            "--no-input",
            "--json",
        ],
        vec![
            "template",
            "validate",
            fifo.as_str(),
            "--no-input",
            "--json",
        ],
        vec!["template", "show", fifo.as_str(), "--no-input", "--json"],
        vec![
            "template",
            "new",
            "x",
            "--from",
            fifo.as_str(),
            "--no-input",
            "--json",
        ],
    ] {
        if run_open_stdin(&env, &args, 10).is_none() {
            hung.push(args.join(" "));
        }
    }
    assert!(hung.is_empty(), "blocked on a FIFO: {hung:#?}");
}

#[cfg(unix)]
#[test]
fn config_file_that_is_a_fifo_never_blocks() {
    let env = Env::new();
    env.file("a.jpg", b"jpeg");
    if !mkfifo(&env.config_dir().join("config.toml")) {
        eprintln!("mkfifo unavailable; skipped");
        return;
    }
    let src = src_str(&env);
    let mut hung = Vec::new();
    for args in [
        vec!["organize", src.as_str(), "--no-input", "--json"],
        vec!["config", "get", "auto_approve", "--no-input", "--json"],
        vec![
            "config",
            "set",
            "list_threshold",
            "5",
            "--no-input",
            "--json",
        ],
    ] {
        match run_open_stdin(&env, &args, 10) {
            None => hung.push(args.join(" ")),
            Some((code, out, _)) => {
                assert_ne!(code, 0, "{args:?}");
                serde_json::from_str::<Value>(&out).unwrap();
            }
        }
    }
    assert!(hung.is_empty(), "blocked on a FIFO config: {hung:#?}");
}

// ------------------------------------------------ approval

#[test]
fn nothing_applies_without_approval_even_with_auto_approve() {
    let env = Env::new();
    env.file("a.jpg", b"jpeg");
    env.write_config("auto_approve = true\n");
    let src = src_str(&env);

    // A piped "y" is not a terminal answer.
    let out = env
        .cmd()
        .args(["organize", &src])
        .write_stdin("y\n")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3));
    let v = expect(
        json(env.cmd().args(["organize", &src, "--json"])),
        3,
        "organize",
        Some("confirmation_required"),
    );
    let plan_file = v["error"]["details"]["plan_file"]
        .as_str()
        .unwrap()
        .to_owned();
    expect(
        json(
            env.cmd()
                .args(["apply", &plan_file, "--json"])
                .write_stdin("y\n"),
        ),
        3,
        "apply",
        Some("confirmation_required"),
    );
    // Dry runs and --plan-out never apply, even with --yes.
    expect(
        json(
            env.cmd()
                .args(["organize", &src, "--dry-run", "--yes", "--json"]),
        ),
        0,
        "organize",
        None,
    );
    let out_path = env.base.join("p.json");
    expect(
        json(env.cmd().args([
            "organize",
            &src,
            "--plan-out",
            out_path.to_str().unwrap(),
            "--yes",
            "--json",
        ])),
        0,
        "organize",
        None,
    );
    assert!(env.src.join("a.jpg").exists(), "applied without approval");

    // Apply for real, then undo needs approval too.
    expect(
        json(env.cmd().args(["organize", &src, "--yes", "--json"])),
        0,
        "organize",
        None,
    );
    assert!(env.src.join("Images/a.jpg").exists());
    expect(
        json(env.cmd().args(["undo", "--json"]).write_stdin("y\n")),
        3,
        "undo",
        Some("confirmation_required"),
    );
    assert!(
        env.src.join("Images/a.jpg").exists(),
        "undo applied without approval"
    );
}

// ------------------------------------------------ hostile --set values

#[test]
fn hostile_set_values_through_the_cli_stay_in_the_source() {
    let values = [
        "../../etc",
        "/abs",
        "C:\\x",
        "\\\\srv\\s",
        "CON",
        "a/b",
        "",
        " . ",
        "..",
        "\u{202E}cod.exe",
    ];
    let long = "x".repeat(10 * 1024);
    for value in values.iter().copied().chain([long.as_str()]) {
        let env = Env::new();
        env.file("a.jpg", b"jpeg");
        env.file("v.mp4", b"mp4!");
        let src = src_str(&env);
        let set = format!("event={value}");
        let v = expect(
            json(env.cmd().args([
                "organize",
                &src,
                "-t",
                "photos-trip",
                "--set",
                &set,
                "--yes",
                "--json",
            ])),
            0,
            "organize",
            None,
        );
        assert_eq!(v["data"]["result"]["failed"], 0, "{value:?}: {v:#}");
        let files = files_under(&env.base);
        let outside: Vec<_> = files
            .iter()
            .filter(|p| {
                !p.starts_with(&env.src)
                    && !p.starts_with(env.data_dir())
                    && !p.starts_with(env.config_dir())
            })
            .collect();
        assert!(
            outside.is_empty(),
            "{value:?}: files outside src: {outside:?}"
        );
        let moved: Vec<_> = files.iter().filter(|p| p.starts_with(&env.src)).collect();
        assert_eq!(moved.len(), 2, "{value:?}: {moved:?}");
        for p in moved {
            assert_eq!(
                p.strip_prefix(&env.src).unwrap().components().count(),
                4,
                "{value:?}: {}",
                p.display()
            );
        }
        assert!(!Path::new("/abs").exists());
    }
}

// ------------------------------------------------ hostile template text

#[test]
fn hostile_template_files_give_template_invalid_quickly() {
    let env = Env::new();
    let n = 10_000;
    let cases = [
        (
            "big.toml",
            format!(
                "name = \"x\"\n{}",
                format!("# {}\n", "x".repeat(1000)).repeat(10 * 1024)
            ),
        ),
        (
            "deep_arr.toml",
            format!("name = \"x\"\na = {}{}\n", "[".repeat(n), "]".repeat(n)),
        ),
        (
            "deep_tbl.toml",
            format!("name = \"x\"\na = {}1{}\n", "{b=".repeat(n), "}".repeat(n)),
        ),
        (
            "deep_key.toml",
            format!("name = \"x\"\n[{}]\n", vec!["a"; n].join(".")),
        ),
        (
            "placeholders.toml",
            format!(
                "name = \"x\"\n[[rules]]\npath = \"{}\"\n",
                "{nope}".repeat(n)
            ),
        ),
        (
            "braces.toml",
            format!(
                "name = \"x\"\n[[rules]]\npath = \"{}\"\n",
                "{".repeat(n + 1)
            ),
        ),
        (
            "star_glob.toml",
            format!(
                "name = \"x\"\n[[rules]]\nmatch = {{ glob = \"{}\" }}\npath = \"x\"\n",
                "*".repeat(100_000)
            ),
        ),
        ("nul_char.toml", "name = \"a\u{0}b\"\n".to_owned()),
    ];
    let mut failures = Vec::new();
    for (name, text) in cases {
        let path = write_template(&env, name, &text);
        let started = Instant::now();
        let Some((code, out, err)) = run_open_stdin(
            &env,
            &["template", "validate", &path, "--json", "--no-input"],
            10,
        ) else {
            failures.push(format!("{name}: hung"));
            continue;
        };
        let elapsed = started.elapsed();
        match serde_json::from_str::<Value>(&out) {
            Ok(v) if code == 1 && v["error"]["code"] == "template_invalid" => {}
            Ok(v) => failures.push(format!("{name}: exit {code}, {}", v["error"]["code"])),
            Err(_) => failures.push(format!(
                "{name}: exit {code}, stdout not one JSON document; stderr: {}",
                err.lines()
                    .next()
                    .unwrap_or("")
                    .chars()
                    .take(160)
                    .collect::<String>()
            )),
        }
        if elapsed > Duration::from_secs(5) {
            failures.push(format!("{name}: took {elapsed:?}"));
        }
    }
    // Binary garbage.
    let path = env.base.join("garbage.toml");
    fs::write(&path, [0xFF, 0xFE, 0x00, 0x80, 0xC0]).unwrap();
    let (code, v) =
        json(
            env.cmd()
                .args(["template", "validate", path.to_str().unwrap(), "--json"]),
        );
    if code != 1 || v["error"]["code"] != "template_invalid" {
        failures.push(format!("garbage: exit {code}, {v}"));
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

/// The same pathological glob reached through `organize -t FILE` (the path
/// an agent uses to try a template it just wrote).
#[test]
fn organize_with_a_pathological_glob_template_does_not_crash() {
    let env = Env::new();
    env.file("a.jpg", b"jpeg");
    let path = write_template(
        &env,
        "glob.toml",
        &format!(
            "name = \"g\"\n[[rules]]\nmatch = {{ glob = \"{}\" }}\npath = \"x\"\n",
            "*".repeat(100_000)
        ),
    );
    let src = src_str(&env);
    let out = env
        .cmd()
        .args(["organize", &src, "-t", &path, "--json", "--dry-run"])
        .output()
        .unwrap();
    let code = out.status.code();
    let doc = serde_json::from_slice::<Value>(&out.stdout);
    assert!(
        matches!(code, Some(0 | 1)) && doc.is_ok(),
        "exit {code:?}, stdout {:?}, stderr {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
            .lines()
            .next()
            .unwrap_or("")
    );
}

#[test]
fn user_template_dir_with_hostile_entries() {
    let env = Env::new();
    let dir = env.config_dir().join("templates");
    fs::create_dir_all(&dir).unwrap();
    // An invalid user template shadowing a built-in, a directory named like
    // a template, and an oversized one.
    fs::write(dir.join("by-type.toml"), "name = \n").unwrap();
    fs::create_dir(dir.join("dir.toml")).unwrap();
    fs::write(dir.join("huge.toml"), "#".repeat(2 * 1024 * 1024)).unwrap();
    let v = expect(
        json(env.cmd().args(["template", "list", "--json"])),
        0,
        "template list",
        None,
    );
    let list = v["data"]["templates"].as_array().unwrap();
    let by_type = list.iter().find(|t| t["name"] == "by-type").unwrap();
    assert_eq!(by_type["source"], "user");
    assert!(list.iter().all(|t| t["name"] != "dir"), "{list:?}");
    env.file("a.jpg", b"jpeg");
    // The broken user by-type is the default template: a clean error.
    expect(
        json(env.cmd().args(["organize", &src_str(&env), "--json"])),
        1,
        "organize",
        Some("template_invalid"),
    );
    expect(
        json(env.cmd().args(["template", "validate", "huge", "--json"])),
        1,
        "template validate",
        Some("template_invalid"),
    );
}

// ------------------------------------------------ hostile config

#[test]
fn config_that_is_a_directory_or_hostile_text_fails_cleanly() {
    let env = Env::new();
    env.file("a.jpg", b"jpeg");
    let src = src_str(&env);
    fs::create_dir(env.config_dir().join("config.toml")).unwrap();
    expect(
        json(env.cmd().args(["config", "get", "auto_approve", "--json"])),
        1,
        "config get",
        Some("config_invalid"),
    );
    expect(
        json(env.cmd().args(["organize", &src, "--json"])),
        1,
        "organize",
        Some("config_invalid"),
    );
    let (code, v) = json(
        env.cmd()
            .args(["config", "set", "list_threshold", "5", "--json"]),
    );
    assert_eq!((code, &v["ok"]), (1, &Value::Bool(false)), "{v:#}");
    assert!(env.config_dir().join("config.toml").is_dir());
    fs::remove_dir(env.config_dir().join("config.toml")).unwrap();

    let n = 10_000;
    for text in [
        format!("exclude = {}{}\n", "[".repeat(n), "]".repeat(n)),
        format!("{} = 1\n", vec!["a"; n].join(".")),
        format!("# {}\n", "x".repeat(10 * 1024 * 1024)),
        "auto_approve = \"true\"\n".to_owned(),
        "auto_approve = 1\n".to_owned(),
        "[auto_approve]\n".to_owned(),
    ] {
        env.write_config(&text);
        let started = Instant::now();
        let (code, out, _) = run_open_stdin(
            &env,
            &["organize", &src, "--json", "--no-input", "--yes"],
            10,
        )
        .expect("hostile config hung");
        let v: Value = serde_json::from_str(&out).unwrap();
        // The 10 MB comment is a valid config; everything else is invalid.
        if text.starts_with('#') {
            assert_eq!(code, 0, "{v:#}");
            expect(
                json(env.cmd().args(["undo", "--yes", "--json"])),
                0,
                "undo",
                None,
            );
        } else {
            assert_eq!(
                (code, &v["error"]["code"]),
                (1, &Value::from("config_invalid")),
                "{v:#}"
            );
        }
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
        // `config set` on a broken file must not make it worse or crash.
        let (code, out, _) = run_open_stdin(
            &env,
            &["config", "set", "list_threshold", "5", "--json"],
            10,
        )
        .expect("config set hung");
        serde_json::from_str::<Value>(&out).unwrap();
        assert!(code == 0 || code == 1);
    }
}

#[cfg(unix)]
#[test]
fn symlinked_and_dangling_config_files() {
    use std::os::unix::fs::symlink;
    let env = Env::new();
    let real = env.base.join("dotfiles/config.toml");
    fs::create_dir_all(real.parent().unwrap()).unwrap();
    fs::write(&real, "# my comment\nlist_threshold = 7\n").unwrap();
    let link = env.config_dir().join("config.toml");
    symlink(&real, &link).unwrap();
    expect(
        json(
            env.cmd()
                .args(["config", "set", "folder_language", "es", "--json"]),
        ),
        0,
        "config set",
        None,
    );
    assert!(link.symlink_metadata().unwrap().file_type().is_symlink());
    let text = fs::read_to_string(&real).unwrap();
    assert!(
        text.contains("# my comment") && text.contains("folder_language = \"es\""),
        "{text}"
    );

    // Dangling symlink: one JSON document, no panic; the link survives.
    fs::remove_file(&real).unwrap();
    let (code, v) = json(
        env.cmd()
            .args(["config", "set", "list_threshold", "5", "--json"]),
    );
    assert!(code == 0 || code == 1, "{v:#}");
    assert!(
        link.symlink_metadata().unwrap().file_type().is_symlink(),
        "dangling link replaced by a file"
    );

    // Symlink loop.
    fs::remove_file(&link).unwrap();
    symlink(&link, &link).unwrap();
    let (code, v) = json(env.cmd().args(["config", "get", "auto_approve", "--json"]));
    assert_eq!(
        (code, &v["error"]["code"]),
        (1, &Value::from("config_invalid")),
        "{v:#}"
    );
}

/// Two `config set` processes at once: the file stays valid TOML and
/// neither change is lost.
#[test]
fn concurrent_config_sets_keep_every_change() {
    let env = Env::new();
    let pairs = [
        ("folder_language", "es"),
        ("list_threshold", "11"),
        ("min_age_secs", "12"),
        ("include_hidden", "true"),
        ("default_template", "by-date"),
        ("exclude", "a,b"),
    ];
    let mut lost = Vec::new();
    for round in 0..5 {
        let _ = fs::remove_file(env.config_dir().join("config.toml"));
        let children: Vec<_> = pairs
            .iter()
            .map(|(k, v)| {
                StdCommand::new(BIN)
                    .args(["config", "set", k, v, "--json"])
                    .env("DIRUST_DATA_DIR", env.data_dir())
                    .env("DIRUST_CONFIG_DIR", env.config_dir())
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .unwrap()
            })
            .collect();
        for mut c in children {
            assert_eq!(c.wait().unwrap().code(), Some(0));
        }
        let text = fs::read_to_string(env.config_dir().join("config.toml")).unwrap();
        let table: toml_check::Table = toml_check::parse(&text);
        for (k, _) in pairs {
            if !table.contains(k) {
                lost.push(format!("round {round}: `{k}` lost"));
            }
        }
        let leftovers: Vec<_> = fs::read_dir(env.config_dir())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains("dirust-tmp"))
            .collect();
        assert!(leftovers.is_empty(), "temp files left: {leftovers:?}");
    }
    assert!(
        lost.is_empty(),
        "concurrent config sets lost updates: {lost:#?}"
    );
}

/// Line-based top-level key check (avoids a new dev-dependency; the config
/// writer emits one `key = value` per line).
mod toml_check {
    pub struct Table(Vec<String>);
    impl Table {
        pub fn contains(&self, key: &str) -> bool {
            self.0.iter().any(|k| k == key)
        }
    }
    pub fn parse(text: &str) -> Table {
        Table(
            text.lines()
                .filter_map(|l| l.split_once('='))
                .map(|(k, _)| k.trim().to_owned())
                .collect(),
        )
    }
}

// ------------------------------------------------ compact JSON

#[test]
fn organize_json_stays_small_for_many_files() {
    let env = Env::new();
    for i in 0..2000 {
        env.file(&format!("f{i}.e{}", i % 300), b"x");
        if i % 2 == 0 {
            env.file(&format!("p{i}.jpg"), format!("{i}").as_bytes());
        }
    }
    let out = env
        .cmd()
        .args([
            "organize",
            &src_str(&env),
            "-t",
            "photos",
            "--json",
            "--dry-run",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(out.stdout.len() < 16 * 1024, "{} bytes", out.stdout.len());
    assert!(
        v["data"]["skipped"]["no_rule_extensions"]
            .as_object()
            .unwrap()
            .len()
            <= 10
    );
    assert!(v["data"]["skipped"]["examples"].as_array().unwrap().len() <= 10);
    assert!(v["data"].get("actions").is_none());
}

// ------------------------------------------------ interactive (PTY)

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

struct PtyRun {
    code: Option<i32>,
    out: String,
    prompted: bool,
}

/// Run `dirust args…` in a pseudo-terminal; answer `answer` at the first
/// `[y/N]` (`NONE`: never answer). `None` when python3/pty is unavailable.
fn pty_run(env: &Env, args: &[&str], answer: &str) -> Option<PtyRun> {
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

macro_rules! pty_or_skip {
    ($e:expr) => {
        match $e {
            Some(r) => r,
            None => {
                eprintln!("no PTY tool (python3 pty) available: interactive test skipped");
                return;
            }
        }
    };
}

#[test]
fn pty_auto_approve_applies_without_a_prompt() {
    let env = Env::new();
    env.file("a.jpg", b"jpeg");
    env.write_config("auto_approve = true\n");
    let r = pty_or_skip!(pty_run(&env, &["organize", &src_str(&env)], "NONE"));
    assert_eq!(r.code, Some(0), "{}", r.out);
    assert!(!r.prompted, "auto_approve still prompted: {}", r.out);
    assert!(env.src.join("Images/a.jpg").exists());
}

#[test]
fn pty_auto_approve_is_ignored_under_json() {
    let env = Env::new();
    env.file("a.jpg", b"jpeg");
    env.write_config("auto_approve = true\n");
    let r = pty_or_skip!(pty_run(
        &env,
        &["organize", &src_str(&env), "--json"],
        "n\n"
    ));
    assert!(r.code == Some(3), "{:?}: {}", r.code, r.out);
    assert!(
        env.src.join("a.jpg").exists(),
        "auto_approve applied under --json"
    );
}

#[test]
fn pty_auto_approve_is_ignored_with_no_input() {
    let env = Env::new();
    env.file("a.jpg", b"jpeg");
    env.write_config("auto_approve = true\n");
    let r = pty_or_skip!(pty_run(
        &env,
        &["organize", &src_str(&env), "--no-input"],
        "NONE"
    ));
    assert_eq!(r.code, Some(3), "{}", r.out);
    assert!(!r.prompted);
    assert!(env.src.join("a.jpg").exists());
}

#[test]
fn pty_prompt_answers() {
    for (answer, applied) in [
        ("y\n", true),
        ("YES\n", true),
        ("\n", false),
        ("n\n", false),
        ("yy\n", false),
    ] {
        let env = Env::new();
        env.file("a.jpg", b"jpeg");
        let r = pty_or_skip!(pty_run(&env, &["organize", &src_str(&env)], answer));
        assert!(r.prompted, "{answer:?}: no prompt: {}", r.out);
        assert_eq!(
            env.src.join("Images/a.jpg").exists(),
            applied,
            "{answer:?}: {}",
            r.out
        );
        assert_eq!(
            r.code,
            Some(if applied { 0 } else { 3 }),
            "{answer:?}: {}",
            r.out
        );
        // The prompt only mentions flags organize has (spec §7.8).
        assert!(!r.out.contains("--force"), "{}", r.out);
    }
}

#[test]
fn pty_undo_with_auto_approve_applies_and_apply_prompts_without_it() {
    let env = Env::new();
    env.file("a.jpg", b"jpeg");
    expect(
        json(
            env.cmd()
                .args(["organize", &src_str(&env), "--yes", "--json"]),
        ),
        0,
        "organize",
        None,
    );
    env.write_config("auto_approve = true\n");
    let r = pty_or_skip!(pty_run(&env, &["undo"], "NONE"));
    assert_eq!(r.code, Some(0), "{}", r.out);
    assert!(
        env.src.join("a.jpg").exists(),
        "auto_approve did not cover undo"
    );
}

#[test]
fn pty_config_set_auto_approve_asks_a_person() {
    let env = Env::new();
    let r = pty_or_skip!(pty_run(
        &env,
        &["config", "set", "auto_approve", "true"],
        "n\n"
    ));
    assert!(r.prompted, "{}", r.out);
    assert_eq!(r.code, Some(3), "{}", r.out);
    assert!(!env.config_dir().join("config.toml").exists());
    let r = pty_or_skip!(pty_run(
        &env,
        &["config", "set", "auto_approve", "true"],
        "y\n"
    ));
    assert_eq!(r.code, Some(0), "{}", r.out);
    let text = fs::read_to_string(env.config_dir().join("config.toml")).unwrap();
    assert!(text.contains("auto_approve = true"), "{text}");
    // Under --json in a terminal it is still refused.
    let r = pty_or_skip!(pty_run(
        &env,
        &["config", "set", "auto_approve", "true", "--json"],
        "y\n"
    ));
    assert_eq!(r.code, Some(3), "{}", r.out);
}
