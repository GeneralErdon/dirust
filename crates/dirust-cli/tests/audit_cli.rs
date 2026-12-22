#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Auditor: CLI contract (one JSON document, exit codes), non-blocking
//! behaviour, journal hostility through the binary, concurrency, Ctrl+C.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command as StdCommand, Stdio};
use std::time::{Duration, Instant};

use assert_cmd::Command;
use dirust_core::fsops::{FileSystem, RealFs};
use dirust_core::journal::Journal;
use dirust_core::journal::lock::ApplyLock;
use dirust_core::plan::{Action, OperationKind, PLAN_FORMAT_VERSION, Plan, temp_name_for};
use serde_json::Value;

const BIN: &str = env!("CARGO_BIN_EXE_dirust");

struct Env {
    _dir: tempfile::TempDir,
    _data_tmp: Option<tempfile::TempDir>,
    base: PathBuf,
    root: PathBuf,
    sorted: PathBuf,
    data: PathBuf,
}

impl Env {
    fn new() -> Env {
        Env::with_data(None)
    }

    /// Data dir on the target dir's filesystem (slower fsync than tmpfs), so
    /// applies of many files take long enough to overlap with other processes.
    fn with_disk_data() -> Env {
        let data_tmp = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        let data = RealFs.canonicalize(data_tmp.path()).unwrap().join("data");
        let mut env = Env::with_data(Some(data));
        env._data_tmp = Some(data_tmp);
        env
    }

    fn with_data(data: Option<PathBuf>) -> Env {
        let dir = tempfile::tempdir().unwrap();
        let base = RealFs.canonicalize(dir.path()).unwrap();
        let root = base.join("root");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("a.txt"), b"alpha").unwrap();
        fs::write(root.join("b.jpg"), b"bravo!").unwrap();
        let sorted = root.join("sorted");
        let data = data.unwrap_or_else(|| base.join("data"));
        Env {
            _dir: dir,
            _data_tmp: None,
            base,
            root,
            sorted,
            data,
        }
    }

    fn cmd(&self) -> Command {
        let mut cmd = Command::cargo_bin("dirust").unwrap();
        cmd.env("DIRUST_DATA_DIR", &self.data)
            .env("DIRUST_CONFIG_DIR", self.base.join("cfg"));
        cmd.timeout(Duration::from_secs(60));
        cmd
    }

    fn std_cmd(&self) -> StdCommand {
        let mut cmd = StdCommand::new(BIN);
        cmd.env("DIRUST_DATA_DIR", &self.data)
            .env("DIRUST_CONFIG_DIR", self.base.join("cfg"));
        cmd
    }

    fn journal(&self) -> PathBuf {
        self.data.join("journal.db")
    }

    fn mv(&self, name: &str) -> Action {
        let from = self.root.join(name);
        let stamp = RealFs.entry(&from).unwrap().1;
        Action::Move {
            from,
            to: self.sorted.join(name),
            stamp,
            pinned: false,
        }
    }

    fn plan(&self, actions: Vec<Action>) -> Plan {
        Plan {
            format_version: PLAN_FORMAT_VERSION,
            kind: OperationKind::Organize,
            roots: vec![self.root.clone()],
            dest: Some(self.sorted.clone()),
            undo_of: None,
            actions,
        }
    }

    fn standard_plan(&self) -> Plan {
        self.plan(vec![
            Action::CreateDir {
                path: self.sorted.clone(),
            },
            self.mv("a.txt"),
            self.mv("b.jpg"),
        ])
    }

    fn write_plan_as(&self, name: &str, plan: &Plan) -> PathBuf {
        let path = self.base.join(name);
        fs::write(&path, plan.to_json().unwrap()).unwrap();
        path
    }

    fn write_plan(&self, plan: &Plan) -> PathBuf {
        self.write_plan_as("plan.json", plan)
    }

    fn untouched(&self) -> bool {
        self.root.join("a.txt").exists()
            && self.root.join("b.jpg").exists()
            && !self.sorted.exists()
    }
}

/// Exit code and stdout parsed as exactly one JSON document (whole stdout).
fn one_doc(stdout: &[u8], code: i32, what: &str) -> Value {
    serde_json::from_slice::<Value>(stdout).unwrap_or_else(|e| {
        panic!(
            "{what}: exit {code}, stdout is not exactly one JSON document ({e}): {:?}",
            String::from_utf8_lossy(stdout)
        )
    })
}

fn json(cmd: &mut Command, what: &str) -> (i32, Value) {
    let out = cmd.output().unwrap();
    let code = out.status.code().unwrap_or(-1);
    let v = one_doc(&out.stdout, code, what);
    assert!(v["ok"].is_boolean(), "{what}: no ok field: {v}");
    assert!(v["command"].is_string(), "{what}: no command field: {v}");
    (code, v)
}

/// An error document with this code and exit status.
fn expect_err(cmd: &mut Command, what: &str, exit: i32, code: &str) -> Value {
    let (got, v) = json(cmd, what);
    assert_eq!(got, exit, "{what}: exit code; doc {v}");
    assert_eq!(v["ok"], false, "{what}: {v}");
    assert_eq!(v["error"]["code"], code, "{what}: {v}");
    assert!(v["error"]["message"].is_string(), "{what}: {v}");
    v
}

/// (relative path, content) of every file under `dir`, plus dirs.
fn tree(dir: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    fn walk(base: &Path, dir: &Path, out: &mut BTreeMap<PathBuf, Option<Vec<u8>>>) {
        for e in fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            let rel = p.strip_prefix(base).unwrap().to_path_buf();
            if fs::symlink_metadata(&p).unwrap().is_dir() {
                out.insert(rel, None);
                walk(base, &p, out);
            } else {
                out.insert(rel, Some(fs::read(&p).unwrap()));
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(dir, dir, &mut out);
    out
}

fn wait_timeout(child: &mut Child, limit: Duration) -> std::process::ExitStatus {
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        if start.elapsed() > limit {
            let _ = child.kill();
            panic!("process did not finish within {limit:?}");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

// ------------------------------------------------------------ JSON contract

#[test]
fn usage_errors_are_one_json_document_with_exit_2() {
    let env = Env::new();
    let cases: &[&[&str]] = &[
        &["--json"],
        &["--json", "bogus"],
        &["--json", "apply"],
        &["--json", "apply", "a", "b"],
        &["--json", "history", "--limit", "abc"],
        &["--json", "history", "--limit", "-1"],
        &["--json", "undo", "abc"],
        &["--json", "undo", "99999999999999999999"],
        &["--json", "undo", "--plan-out"],
        &["apply", "--json", "--bogus", "x"],
    ];
    for args in cases {
        let what = args.join(" ");
        expect_err(env.cmd().args(*args), &what, 2, "usage_error");
    }
}

#[test]
fn plan_file_errors_are_one_json_document_with_exit_1() {
    let env = Env::new();
    let missing = env.base.join("missing.json");
    expect_err(
        env.cmd()
            .args(["--json", "apply"])
            .arg(&missing)
            .arg("--yes"),
        "missing plan",
        1,
        "io_error",
    );
    expect_err(
        env.cmd()
            .args(["--json", "apply"])
            .arg(&env.root)
            .arg("--yes"),
        "plan is a directory",
        1,
        "io_error",
    );
    let empty = env.base.join("empty.json");
    fs::write(&empty, b"").unwrap();
    expect_err(
        env.cmd().args(["--json", "apply"]).arg(&empty).arg("--yes"),
        "empty plan",
        1,
        "invalid_plan",
    );
    let binary = env.base.join("binary.json");
    fs::write(&binary, b"{\xff\xfe\x00}").unwrap();
    expect_err(
        env.cmd()
            .args(["--json", "apply"])
            .arg(&binary)
            .arg("--yes"),
        "non-UTF-8 plan",
        1,
        "invalid_plan",
    );
    let v2 = env.base.join("v2.json");
    fs::write(
        &v2,
        env.standard_plan()
            .to_json()
            .unwrap()
            .replace("\"format_version\": 1", "\"format_version\": 2"),
    )
    .unwrap();
    expect_err(
        env.cmd().args(["--json", "apply"]).arg(&v2).arg("--yes"),
        "future plan version",
        1,
        "invalid_plan",
    );
    let dup = env.base.join("dup.json");
    fs::write(
        &dup,
        env.standard_plan().to_json().unwrap().replacen(
            "\"kind\": \"organize\"",
            "\"kind\": \"organize\", \"kind\": \"undo\"",
            1,
        ),
    )
    .unwrap();
    expect_err(
        env.cmd().args(["--json", "apply"]).arg(&dup).arg("--yes"),
        "duplicate key",
        1,
        "invalid_plan",
    );
    assert!(env.untouched());
}

#[test]
fn undo_and_history_error_paths_follow_the_table() {
    let env = Env::new();
    let (code, v) = json(env.cmd().args(["--json", "history"]), "empty history");
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["data"]["operations"], serde_json::json!([]));
    expect_err(
        env.cmd().args(["--json", "undo"]),
        "undo empty",
        1,
        "nothing_to_undo",
    );
    expect_err(
        env.cmd().args(["--json", "undo", "999"]),
        "undo 999",
        1,
        "not_found",
    );
    // `undo -1`: a usage error or a clean not_found, but one document either way.
    let (code, v) = json(env.cmd().args(["--json", "undo", "--", "-1"]), "undo -1");
    assert!(matches!(code, 1 | 2), "{v}");

    let plan = env.write_plan(&env.standard_plan());
    let (code, v) = json(
        env.cmd().args(["--json", "apply"]).arg(&plan).arg("--yes"),
        "apply",
    );
    assert_eq!(code, 0, "{v}");
    let op = v["data"]["operation"].as_i64().unwrap();

    expect_err(
        env.cmd().args(["--json", "undo"]),
        "undo without --yes",
        3,
        "confirmation_required",
    );
    expect_err(
        env.cmd().args(["--json", "--no-input", "undo"]),
        "undo --no-input",
        3,
        "confirmation_required",
    );
    let out = env.base.join("undo.json");
    fs::write(&out, b"precious").unwrap();
    expect_err(
        env.cmd().args(["--json", "undo", "--plan-out"]).arg(&out),
        "plan-out exists",
        1,
        "io_error",
    );
    assert_eq!(fs::read(&out).unwrap(), b"precious");
    expect_err(
        env.cmd()
            .args(["--json", "undo", "--plan-out"])
            .arg(env.base.join("no/such/dir/u.json")),
        "plan-out parent missing",
        1,
        "io_error",
    );

    let (code, v) = json(env.cmd().args(["--json", "undo", "--yes"]), "undo");
    assert_eq!(code, 0, "{v}");
    let undo_op = v["data"]["operation"].as_i64().unwrap();
    expect_err(
        env.cmd().args(["--json", "undo", "--yes", &op.to_string()]),
        "undo twice",
        1,
        "already_undone",
    );
    expect_err(
        env.cmd()
            .args(["--json", "undo", "--yes", &undo_op.to_string()]),
        "undo of undo",
        1,
        "is_undo",
    );
    expect_err(
        env.cmd().args(["--json", "undo"]),
        "nothing left",
        1,
        "nothing_to_undo",
    );
    let (code, v) = json(
        env.cmd()
            .args(["--json", "history", "--limit", "18446744073709551615"]),
        "huge limit",
    );
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["data"]["operations"].as_array().unwrap().len(), 2);
}

#[test]
fn stopped_plan_exits_1_with_one_document() {
    let env = Env::new();
    fs::write(&env.sorted, b"a file where the folder should be").unwrap();
    let plan = env.write_plan(&env.standard_plan());
    let (code, v) = json(
        env.cmd().args(["--json", "apply"]).arg(&plan).arg("--yes"),
        "stopped",
    );
    assert_eq!(code, 1, "{v}");
    assert_eq!(v["data"]["status"], "stopped", "{v}");
    assert!(env.root.join("a.txt").exists());
}

#[test]
fn organize_plan_with_unknown_undo_of_is_reported_as_a_plan_problem() {
    let env = Env::new();
    let mut plan = env.standard_plan();
    plan.undo_of = Some(4242);
    let path = env.write_plan(&plan);
    let (code, v) = json(
        env.cmd().args(["--json", "apply"]).arg(&path).arg("--yes"),
        "undo_of",
    );
    assert_eq!(code, 1, "{v}");
    let err = v["error"]["code"].as_str().unwrap_or_default();
    assert!(
        matches!(err, "plan_rejected" | "invalid_plan"),
        "a bad field in the plan is reported as {err:?} (the journal is fine): {v}"
    );
    assert!(env.untouched());
}

// ------------------------------------------------------------ journal hostility via the binary

#[test]
fn unusable_journal_never_lets_a_move_through() {
    // Garbage file.
    let env = Env::new();
    fs::create_dir_all(&env.data).unwrap();
    fs::write(env.journal(), vec![0x5au8; 8192]).unwrap();
    let plan = env.write_plan(&env.standard_plan());
    expect_err(
        env.cmd().args(["--json", "apply"]).arg(&plan).arg("--yes"),
        "garbage journal: apply",
        1,
        "journal_unavailable",
    );
    expect_err(
        env.cmd().args(["--json", "history"]),
        "garbage journal: history",
        1,
        "journal_unavailable",
    );
    expect_err(
        env.cmd().args(["--json", "undo", "--yes"]),
        "garbage journal: undo",
        1,
        "journal_unavailable",
    );
    assert!(env.untouched());

    // journal.db is a directory.
    let env = Env::new();
    fs::create_dir_all(env.journal()).unwrap();
    let plan = env.write_plan(&env.standard_plan());
    expect_err(
        env.cmd().args(["--json", "apply"]).arg(&plan).arg("--yes"),
        "journal is a dir",
        1,
        "journal_unavailable",
    );
    assert!(env.untouched());

    // The data dir is a regular file.
    let env = Env::new();
    fs::write(&env.data, b"not a dir").unwrap();
    let plan = env.write_plan(&env.standard_plan());
    expect_err(
        env.cmd().args(["--json", "apply"]).arg(&plan).arg("--yes"),
        "data dir is a file: apply",
        1,
        "journal_unavailable",
    );
    let (code, v) = json(
        env.cmd().args(["--json", "history"]),
        "data dir is a file: history",
    );
    assert!(matches!(code, 0 | 1), "{v}");
    assert!(env.untouched());
}

#[test]
fn newer_journal_schema_is_journal_too_new_everywhere() {
    let env = Env::new();
    drop(Journal::open(&env.journal()).unwrap());
    rusqlite_free_set_user_version(&env.journal(), 99);
    let plan = env.write_plan(&env.standard_plan());
    expect_err(
        env.cmd().args(["--json", "apply"]).arg(&plan).arg("--yes"),
        "apply",
        1,
        "journal_too_new",
    );
    expect_err(
        env.cmd().args(["--json", "history"]),
        "history",
        1,
        "journal_too_new",
    );
    expect_err(
        env.cmd().args(["--json", "undo"]),
        "undo",
        1,
        "journal_too_new",
    );
    assert!(env.untouched());
}

/// Set `PRAGMA user_version` by patching the SQLite header (offset 60, big endian),
/// so the CLI tests need no rusqlite dependency.
fn rusqlite_free_set_user_version(path: &Path, version: u32) {
    let mut bytes = fs::read(path).unwrap();
    bytes[60..64].copy_from_slice(&version.to_be_bytes());
    fs::write(path, bytes).unwrap();
}

#[test]
fn truncated_journal_never_lets_a_move_go_unrecorded() {
    let env = Env::new();
    // Grow the journal: several operations with many actions.
    for round in 0..6 {
        let dir = env.root.join(format!("r{round}"));
        fs::create_dir(&dir).unwrap();
        let mut actions = vec![Action::CreateDir {
            path: env.sorted.join(format!("r{round}")),
        }];
        if round == 0 {
            actions.insert(
                0,
                Action::CreateDir {
                    path: env.sorted.clone(),
                },
            );
        }
        for i in 0..60 {
            let from = dir.join(format!("file-with-a-long-name-{i:04}.txt"));
            fs::write(&from, format!("{round}-{i}")).unwrap();
            let stamp = RealFs.entry(&from).unwrap().1;
            actions.push(Action::Move {
                to: env
                    .sorted
                    .join(format!("r{round}"))
                    .join(from.file_name().unwrap()),
                from,
                stamp,
                pinned: false,
            });
        }
        let plan = env.write_plan_as(&format!("p{round}.json"), &env.plan(actions));
        let (code, v) = json(
            env.cmd().args(["--json", "apply"]).arg(&plan).arg("--yes"),
            "grow",
        );
        assert_eq!(code, 0, "{v}");
    }
    let len = fs::metadata(env.journal()).unwrap().len();
    assert!(
        len > 8192,
        "journal too small to truncate meaningfully: {len}"
    );
    let f = fs::OpenOptions::new()
        .write(true)
        .open(env.journal())
        .unwrap();
    f.set_len(len / 2).unwrap();
    drop(f);

    let plan = env.write_plan(&env.plan(vec![Action::Move {
        from: env.root.join("a.txt"),
        to: env.sorted.join("a.txt"),
        stamp: RealFs.entry(&env.root.join("a.txt")).unwrap().1,
        pinned: false,
    }]));
    let (code, v) = json(
        env.cmd().args(["--json", "apply"]).arg(&plan).arg("--yes"),
        "corrupt",
    );
    if code == 0 {
        let (hcode, h) = json(
            env.cmd().args(["--json", "history"]),
            "history after corrupt",
        );
        assert_eq!(hcode, 0, "file moved but history unreadable: {h}");
        let op = &v["data"]["operation"];
        assert!(
            h["data"]["operations"]
                .as_array()
                .unwrap()
                .iter()
                .any(|o| &o["id"] == op),
            "moved without a readable record: {h}"
        );
    } else {
        assert_eq!(code, 1, "{v}");
        assert_eq!(v["error"]["code"], "journal_unavailable", "{v}");
        assert!(
            env.root.join("a.txt").exists(),
            "a.txt moved despite a corrupt journal"
        );
    }
}

// ------------------------------------------------------------ never blocks

#[test]
fn no_input_never_blocks_even_with_an_open_stdin() {
    let env = Env::new();
    let plan = env.write_plan(&env.standard_plan());
    let runs: Vec<Vec<&std::ffi::OsStr>> = vec![
        vec![
            "--json".as_ref(),
            "--no-input".as_ref(),
            "apply".as_ref(),
            plan.as_os_str(),
        ],
        vec!["--json".as_ref(), "apply".as_ref(), plan.as_os_str()],
        vec!["--no-input".as_ref(), "apply".as_ref(), plan.as_os_str()],
        vec!["apply".as_ref(), plan.as_os_str()],
    ];
    for args in runs {
        let mut child = env
            .std_cmd()
            .args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take(); // kept open, never written
        let status = wait_timeout(&mut child, Duration::from_secs(10));
        drop(stdin);
        assert_eq!(status.code(), Some(3), "{args:?}");
    }
    assert!(env.untouched());
    // And with stdin closed outright.
    expect_err(
        env.cmd().args(["--json", "--no-input", "undo"]),
        "closed stdin",
        1,
        "nothing_to_undo",
    );
}

/// Exit codes are a contract (0-4). Writing a human error to a stderr whose
/// reader went away must not turn into a panic (exit 101).
#[cfg(unix)]
#[test]
fn closed_stderr_pipe_keeps_the_exit_code_contract() {
    let env = Env::new();
    let mut child = env
        .std_cmd()
        .arg("undo")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stderr.take()); // reader gone before the child writes
    let status = wait_timeout(&mut child, Duration::from_secs(10));
    assert_eq!(
        status.code(),
        Some(1),
        "nothing_to_undo with a closed stderr pipe exited with {status:?}"
    );
}

// ------------------------------------------------------------ lock / reconcile

/// A crashed apply left a pending row and its temp file. While another process
/// holds the apply lock, no command may reconcile, alter rows or temp files.
#[test]
fn commands_started_while_an_apply_holds_the_lock_alter_nothing() {
    let env = Env::new();
    fs::create_dir(&env.sorted).unwrap();
    let plan = env.plan(vec![env.mv("a.txt")]);
    let (op, temp) = {
        let mut j = Journal::open(&env.journal()).unwrap();
        let op = j.begin_operation(&plan).unwrap();
        j.record_pending(op, 0, &plan.actions[0]).unwrap();
        let temp = env.sorted.join(temp_name_for(op.0, 0));
        fs::write(&temp, b"half a cop").unwrap();
        (op, temp)
    };
    let lock = ApplyLock::acquire(&env.data.join("apply.lock")).unwrap();
    let plan_path = env.write_plan(&env.plan(vec![env.mv("b.jpg")]));
    let plan_out = env.base.join("undo-plan.json");
    expect_err(
        env.cmd().args(["--json", "undo", "--yes"]),
        "undo",
        1,
        "apply_locked",
    );
    expect_err(
        env.cmd().args(["--json", "undo", "--dry-run"]),
        "undo dry",
        1,
        "apply_locked",
    );
    expect_err(
        env.cmd()
            .args(["--json", "undo", "--plan-out"])
            .arg(&plan_out),
        "undo plan-out",
        1,
        "apply_locked",
    );
    expect_err(
        env.cmd()
            .args(["--json", "apply"])
            .arg(&plan_path)
            .arg("--yes"),
        "apply",
        1,
        "apply_locked",
    );
    let (code, v) = json(env.cmd().args(["--json", "history"]), "history");
    assert_eq!(code, 0, "{v}");
    drop(lock);

    assert!(temp.exists(), "temp file of the running apply was touched");
    assert!(!plan_out.exists());
    let j = Journal::open_read_only(&env.journal()).unwrap().unwrap();
    let rows = j.actions(op).unwrap();
    assert_eq!(format!("{:?}", rows[0].status), "Pending", "{rows:?}");
    assert_eq!(j.list_operations(10).unwrap().len(), 1);
    assert!(env.root.join("a.txt").exists() && env.root.join("b.jpg").exists());
}

/// Plan (Task 10): "include `reconciled` in JSON data" for apply/undo startup,
/// including `--dry-run` — otherwise an agent is never told about the recovery.
#[test]
fn undo_dry_run_json_reports_reconciled_actions() {
    let env = Env::new();
    let plan = env.write_plan(&env.standard_plan());
    let (code, v) = json(
        env.cmd().args(["--json", "apply"]).arg(&plan).arg("--yes"),
        "apply",
    );
    assert_eq!(code, 0, "{v}");
    // A later apply crashed with a pending move of a new file.
    fs::write(env.root.join("c.txt"), b"charlie").unwrap();
    {
        let crashed = env.plan(vec![env.mv("c.txt")]);
        let mut j = Journal::open(&env.journal()).unwrap();
        let op = j.begin_operation(&crashed).unwrap();
        j.record_pending(op, 0, &crashed.actions[0]).unwrap();
    }
    let (code, v) = json(env.cmd().args(["--json", "undo", "--dry-run"]), "dry run");
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["data"]["plan"]["kind"], "undo", "{v}");
    let reconciled = v["data"]["reconciled"].as_array();
    assert!(
        reconciled.is_some_and(|r| r.len() == 1),
        "the dry run reconciled a crashed action but did not say so: {v}"
    );
}

#[test]
fn two_concurrent_applies_exactly_one_proceeds() {
    let env = Env::with_disk_data();
    let mut actions = vec![Action::CreateDir {
        path: env.sorted.clone(),
    }];
    for i in 0..300 {
        let name = format!("f{i:04}.txt");
        fs::write(env.root.join(&name), format!("{i}")).unwrap();
        actions.push(env.mv(&name));
    }
    let plan = env.write_plan(&env.plan(actions));
    let spawn = || {
        env.std_cmd()
            .args(["--json", "apply"])
            .arg(&plan)
            .arg("--yes")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    };
    let (a, b) = (spawn(), spawn());
    let outs = [a.wait_with_output().unwrap(), b.wait_with_output().unwrap()];
    let mut successes = 0;
    for out in &outs {
        let code = out.status.code().unwrap();
        let v = one_doc(&out.stdout, code, "concurrent apply");
        match code {
            0 => successes += 1,
            1 => assert!(
                matches!(
                    v["error"]["code"].as_str(),
                    Some("apply_locked" | "stale_plan")
                ),
                "{v}"
            ),
            _ => panic!("unexpected exit {code}: {v}"),
        }
    }
    assert_eq!(successes, 1);
    let (code, h) = json(env.cmd().args(["--json", "history"]), "history");
    assert_eq!(code, 0);
    assert_eq!(h["data"]["operations"].as_array().unwrap().len(), 1, "{h}");
    for i in 0..300 {
        assert!(env.sorted.join(format!("f{i:04}.txt")).exists());
    }
}

/// Ctrl+C mid-apply: the current action finishes, exit 4 (`cancelled`), the
/// journal has no pending row, and `undo` restores the tree.
#[cfg(unix)]
#[test]
fn sigint_mid_apply_cancels_cleanly_and_undo_restores() {
    let env = Env::with_disk_data();
    let mut actions = vec![Action::CreateDir {
        path: env.sorted.clone(),
    }];
    for i in 0..400 {
        let name = format!("f{i:04}.txt");
        fs::write(env.root.join(&name), format!("{i}")).unwrap();
        actions.push(env.mv(&name));
    }
    let before = tree(&env.root);
    let plan = env.write_plan_as("plan.json", &env.plan(actions));
    let mut child = env
        .std_cmd()
        .args(["--json", "apply"])
        .arg(&plan)
        .arg("--yes")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let start = Instant::now();
    while !(env.sorted.exists() && fs::read_dir(&env.sorted).unwrap().next().is_some()) {
        if child.try_wait().unwrap().is_some() || start.elapsed() > Duration::from_secs(20) {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    let _ = StdCommand::new("kill")
        .args(["-INT", &child.id().to_string()])
        .status();
    let status = wait_timeout(&mut child, Duration::from_secs(60));
    let mut stdout = Vec::new();
    std::io::Read::read_to_end(&mut child.stdout.take().unwrap(), &mut stdout).unwrap();
    let code = status
        .code()
        .unwrap_or_else(|| panic!("killed by signal: {status:?}"));
    let v = one_doc(&stdout, code, "sigint");
    match code {
        4 => assert_eq!(v["data"]["status"], "cancelled", "{v}"),
        0 => assert_eq!(v["data"]["status"], "completed", "{v}"),
        _ => panic!("unexpected exit {code}: {v}"),
    }
    let j = Journal::open_read_only(&env.journal()).unwrap().unwrap();
    assert!(j.pending_actions().unwrap().is_empty());
    drop(j);
    let (code, v) = json(env.cmd().args(["--json", "undo", "--yes"]), "undo");
    assert_eq!(code, 0, "{v}");
    assert_eq!(tree(&env.root), before);
}

// ------------------------------------------------------------ names and paths

#[cfg(target_os = "linux")]
#[test]
fn non_utf8_paths_round_trip_through_the_binary() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    let env = Env::new();
    let from = env.root.join(OsStr::from_bytes(b"caf\xe9.txt"));
    fs::write(&from, b"latin1").unwrap();
    let to = env.sorted.join(OsStr::from_bytes(b"caf\xe9.txt"));
    let stamp = RealFs.entry(&from).unwrap().1;
    let before = tree(&env.root);
    let plan = env.write_plan(&env.plan(vec![
        Action::CreateDir {
            path: env.sorted.clone(),
        },
        Action::Move {
            from: from.clone(),
            to: to.clone(),
            stamp,
            pinned: false,
        },
    ]));
    assert!(fs::read_to_string(&plan).unwrap().contains("unix_bytes"));
    let (code, v) = json(
        env.cmd().args(["--json", "apply"]).arg(&plan).arg("--yes"),
        "apply",
    );
    assert_eq!(code, 0, "{v}");
    assert_eq!(fs::read(&to).unwrap(), b"latin1");
    let (code, v) = json(env.cmd().args(["--json", "undo", "--dry-run"]), "dry");
    assert_eq!(code, 0, "{v}");
    assert!(v.to_string().contains("unix_bytes"), "{v}");
    let (code, v) = json(env.cmd().args(["--json", "undo", "--yes"]), "undo");
    assert_eq!(code, 0, "{v}");
    assert_eq!(tree(&env.root), before);

    // Rejections carry the lossless path in details.
    let outside = env.base.join(OsStr::from_bytes(b"out\xff"));
    let bad = env.write_plan_as(
        "bad.json",
        &env.plan(vec![Action::Move {
            from,
            to: outside,
            stamp,
            pinned: false,
        }]),
    );
    let v = expect_err(
        env.cmd().args(["--json", "apply"]).arg(&bad).arg("--yes"),
        "rejected",
        1,
        "plan_rejected",
    );
    assert!(
        v["error"]["details"]["path"]["unix_bytes"].is_string(),
        "{v}"
    );
}

#[test]
fn data_dir_with_uri_and_glob_characters_works() {
    let name = if cfg!(windows) {
        "da ta#1%25[x]{y}"
    } else {
        "da ta#1%25?[x]{y}"
    };
    let tmp = tempfile::tempdir().unwrap();
    let data = RealFs.canonicalize(tmp.path()).unwrap().join(name);
    let env = Env::with_data(Some(data));
    let before = tree(&env.root);
    let plan = env.write_plan(&env.standard_plan());
    let (code, v) = json(
        env.cmd().args(["--json", "apply"]).arg(&plan).arg("--yes"),
        "apply",
    );
    assert_eq!(code, 0, "{v}");
    assert!(env.journal().exists());
    let (code, v) = json(env.cmd().args(["--json", "history"]), "history");
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["data"]["operations"].as_array().unwrap().len(), 1);

    // Read-only data dir: history falls back to an immutable URI read.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&env.data, fs::Permissions::from_mode(0o555)).unwrap();
        let out = env.cmd().args(["--json", "history"]).output().unwrap();
        fs::set_permissions(&env.data, fs::Permissions::from_mode(0o755)).unwrap();
        let code = out.status.code().unwrap();
        let v = one_doc(&out.stdout, code, "read-only history");
        assert_eq!(code, 0, "{v}");
        assert_eq!(v["data"]["operations"].as_array().unwrap().len(), 1, "{v}");
    }

    let (code, v) = json(env.cmd().args(["--json", "undo", "--yes"]), "undo");
    assert_eq!(code, 0, "{v}");
    assert_eq!(tree(&env.root), before);
}

#[test]
fn human_mode_errors_go_to_stderr_only() {
    let env = Env::new();
    let out = env.cmd().arg("undo").output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(
        out.stdout.is_empty(),
        "{:?}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(!out.stderr.is_empty());
    let out = env.cmd().args(["--quiet", "history"]).output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stdout.is_empty());
}
