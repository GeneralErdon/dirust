#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};

use assert_cmd::Command;
use dirust_core::fsops::{FileSystem, RealFs};
use dirust_core::plan::{Action, OperationKind, PLAN_FORMAT_VERSION, Plan};
use serde_json::Value;

struct Env {
    _dir: tempfile::TempDir,
    base: PathBuf,
    root: PathBuf,
    sorted: PathBuf,
}

impl Env {
    fn new() -> Env {
        let dir = tempfile::tempdir().unwrap();
        let base = RealFs.canonicalize(dir.path()).unwrap();
        let root = base.join("root");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("a.txt"), b"alpha").unwrap();
        fs::write(root.join("b.jpg"), b"bravo!").unwrap();
        let sorted = root.join("sorted");
        Env {
            _dir: dir,
            base,
            root,
            sorted,
        }
    }

    fn data_dir(&self) -> PathBuf {
        self.base.join("data")
    }

    fn cmd(&self) -> Command {
        let mut cmd = Command::cargo_bin("dirust").unwrap();
        cmd.env("DIRUST_DATA_DIR", self.data_dir())
            .env("DIRUST_CONFIG_DIR", self.base.join("cfg"));
        cmd.timeout(std::time::Duration::from_secs(30));
        cmd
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

    fn write_plan(&self, plan: &Plan) -> PathBuf {
        let path = self.base.join("plan.json");
        fs::write(&path, plan.to_json().unwrap()).unwrap();
        path
    }
}

/// Run and return (exit code, stdout parsed as exactly one JSON document).
fn json(cmd: &mut Command) -> (i32, Value) {
    let out = cmd.output().unwrap();
    let code = out.status.code().unwrap();
    let value: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "stdout is not one JSON document ({e}): {}",
            String::from_utf8_lossy(&out.stdout)
        )
    });
    (code, value)
}

fn moved(env: &Env) -> bool {
    env.sorted.join("a.txt").exists() && !env.root.join("a.txt").exists()
}

#[test]
fn apply_with_yes_and_json_moves_files() {
    let env = Env::new();
    let plan = env.write_plan(&env.standard_plan());
    let (code, v) = json(env.cmd().arg("--json").arg("apply").arg(&plan).arg("--yes"));
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["ok"], true);
    assert_eq!(v["command"], "apply");
    assert_eq!(v["data"]["status"], "completed");
    assert!(moved(&env));
}

#[test]
fn apply_without_yes_and_without_tty_needs_confirmation() {
    let env = Env::new();
    let plan = env.write_plan(&env.standard_plan());
    let (code, v) = json(env.cmd().args(["--json", "apply"]).arg(&plan));
    assert_eq!(code, 3);
    assert_eq!(v["error"]["code"], "confirmation_required");
    assert!(!moved(&env));
}

#[test]
fn invalid_plan_json_is_reported() {
    let env = Env::new();
    let path = env.base.join("plan.json");
    fs::write(&path, b"{ not json").unwrap();
    let (code, v) = json(env.cmd().args(["--json", "apply"]).arg(&path).arg("--yes"));
    assert_eq!(code, 1);
    assert_eq!(v["ok"], false);
    assert_eq!(v["error"]["code"], "invalid_plan");
}

#[test]
fn tampered_plan_is_rejected() {
    let env = Env::new();
    let from = env.root.join("a.txt");
    let stamp = RealFs.entry(&from).unwrap().1;
    let tampered = env.plan(vec![Action::Move {
        from,
        to: env.base.join("elsewhere.txt"),
        stamp,
        pinned: false,
    }]);
    let plan = env.write_plan(&tampered);
    let (code, v) = json(env.cmd().args(["--json", "apply"]).arg(&plan).arg("--yes"));
    assert_eq!(code, 1);
    assert_eq!(v["error"]["code"], "plan_rejected");
    assert_eq!(v["error"]["details"]["seq"], 0);
    assert_eq!(v["error"]["details"]["reason"], "outside_dest");
    assert!(env.root.join("a.txt").exists());
}

#[test]
fn stale_plan_is_reported() {
    let env = Env::new();
    let plan = env.write_plan(&env.standard_plan());
    fs::write(env.root.join("a.txt"), b"changed after planning").unwrap();
    let (code, v) = json(env.cmd().args(["--json", "apply"]).arg(&plan).arg("--yes"));
    assert_eq!(code, 1);
    assert_eq!(v["error"]["code"], "stale_plan");
    assert!(!env.sorted.exists());
}

#[test]
fn partial_apply_exits_4() {
    let env = Env::new();
    let plan = env.write_plan(&env.standard_plan());
    fs::create_dir(&env.sorted).unwrap();
    fs::write(env.sorted.join("a.txt"), b"occupied").unwrap();
    let (code, v) = json(env.cmd().args(["--json", "apply"]).arg(&plan).arg("--yes"));
    assert_eq!(code, 4, "{v}");
    assert_eq!(v["data"]["status"], "partial");
    assert_eq!(fs::read(env.sorted.join("a.txt")).unwrap(), b"occupied");
}

#[test]
fn history_lists_operations_as_json() {
    let env = Env::new();
    let (code, v) = json(env.cmd().args(["--json", "history"]));
    assert_eq!(code, 0);
    assert_eq!(
        v["data"]["operations"].as_array().unwrap().len(),
        0,
        "missing journal = empty history"
    );

    let plan = env.write_plan(&env.standard_plan());
    env.cmd()
        .arg("apply")
        .arg(&plan)
        .arg("--yes")
        .assert()
        .success();
    let (code, v) = json(env.cmd().args(["--json", "history"]));
    assert_eq!(code, 0);
    let ops = v["data"]["operations"].as_array().unwrap();
    assert_eq!(ops.len(), 1);
    assert_eq!(ops[0]["kind"], "organize");
    assert_eq!(ops[0]["status"], "completed");
}

#[test]
fn undo_dry_run_changes_nothing_and_prints_plan() {
    let env = Env::new();
    let plan = env.write_plan(&env.standard_plan());
    env.cmd()
        .arg("apply")
        .arg(&plan)
        .arg("--yes")
        .assert()
        .success();
    let (code, v) = json(env.cmd().args(["--json", "undo", "--dry-run"]));
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["data"]["plan"]["kind"], "undo");
    assert!(moved(&env));
}

#[test]
fn undo_plan_out_then_apply_restores() {
    let env = Env::new();
    let plan = env.write_plan(&env.standard_plan());
    env.cmd()
        .arg("apply")
        .arg(&plan)
        .arg("--yes")
        .assert()
        .success();
    let out = env.base.join("undo.json");
    let (code, v) = json(env.cmd().args(["--json", "undo", "--plan-out"]).arg(&out));
    assert_eq!(code, 0, "{v}");
    assert!(out.exists());
    assert!(moved(&env));
    let (code, v) = json(env.cmd().args(["--json", "apply"]).arg(&out).arg("--yes"));
    assert_eq!(code, 0, "{v}");
    assert_eq!(fs::read(env.root.join("a.txt")).unwrap(), b"alpha");
    assert!(!env.sorted.exists());
}

#[test]
fn undo_with_yes_restores() {
    let env = Env::new();
    let plan = env.write_plan(&env.standard_plan());
    env.cmd()
        .arg("apply")
        .arg(&plan)
        .arg("--yes")
        .assert()
        .success();
    let (code, v) = json(env.cmd().args(["--json", "undo", "--yes"]));
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["data"]["status"], "completed");
    assert_eq!(fs::read(env.root.join("b.jpg")).unwrap(), b"bravo!");
}

#[test]
fn error_after_recovery_still_reports_reconciled_actions() {
    // Final ruling (audit #12): every envelope after the session opens says
    // whether a crash was recovered, errors included.
    let env = Env::new();
    {
        let crashed = env.plan(vec![env.mv("a.txt")]);
        let mut j =
            dirust_core::journal::Journal::open(&env.data_dir().join("journal.db")).unwrap();
        let op = j.begin_operation(&crashed).unwrap();
        j.record_pending(op, 0, &crashed.actions[0]).unwrap();
    }
    // The pending move never started: it resolves to failed, nothing to undo.
    let (code, v) = json(env.cmd().args(["--json", "undo", "--yes"]));
    assert_eq!(code, 1, "{v}");
    assert_eq!(v["error"]["code"], "nothing_to_undo", "{v}");
    let reconciled = v["error"]["details"]["reconciled"].as_array();
    assert!(reconciled.is_some_and(|r| r.len() == 1), "{v}");
}

/// An endless or huge "plan" must be refused, not read until memory runs out.
#[cfg(unix)]
#[test]
fn endless_plan_input_is_refused() {
    let env = Env::new();
    let (code, v) = json(env.cmd().args(["--json", "apply", "/dev/zero", "--yes"]));
    assert_eq!(code, 1, "{v}");
    assert_eq!(v["error"]["code"], "invalid_plan", "{v}");
}

#[test]
fn undo_on_empty_history_is_nothing_to_undo() {
    let env = Env::new();
    let (code, v) = json(env.cmd().args(["--json", "undo", "--yes"]));
    assert_eq!(code, 1);
    assert_eq!(v["error"]["code"], "nothing_to_undo");
}

#[test]
fn every_error_path_emits_exactly_one_json_document() {
    let env = Env::new();
    let missing = env.base.join("missing.json");
    let garbage = env.base.join("garbage.json");
    fs::write(&garbage, b"\x00\xff garbage").unwrap();
    let cases: Vec<Vec<String>> = vec![
        vec![
            "apply".into(),
            missing.display().to_string(),
            "--yes".into(),
        ],
        vec![
            "apply".into(),
            garbage.display().to_string(),
            "--yes".into(),
        ],
        vec!["undo".into(), "--yes".into()],
        vec!["undo".into(), "12345".into(), "--yes".into()],
        vec!["apply".into(), "--bogus".into()],
        vec!["frobnicate".into()],
    ];
    for args in cases {
        let (code, v) = json(env.cmd().arg("--json").args(&args));
        assert_ne!(code, 0, "{args:?}");
        assert_eq!(v["ok"], false, "{args:?}: {v}");
        assert!(v["error"]["code"].is_string(), "{args:?}: {v}");
    }
}

#[test]
fn filenames_starting_with_dash_work() {
    let env = Env::new();
    fs::write(env.root.join("-rf.txt"), b"dash").unwrap();
    let plan = env.write_plan(&env.plan(vec![
        Action::CreateDir {
            path: env.sorted.clone(),
        },
        env.mv("-rf.txt"),
    ]));
    let (code, v) = json(env.cmd().arg("--json").arg("apply").arg(&plan).arg("--yes"));
    assert_eq!(code, 0, "{v}");
    assert_eq!(fs::read(env.sorted.join("-rf.txt")).unwrap(), b"dash");
}

#[test]
fn bad_flag_with_json_is_one_json_document() {
    let env = Env::new();
    let (code, v) = json(env.cmd().args(["--json", "apply", "--bogus"]));
    assert_eq!(code, 2);
    assert_eq!(v["error"]["code"], "usage_error");
}

#[test]
fn second_apply_while_locked_changes_nothing() {
    let env = Env::new();
    let plan = env.write_plan(&env.standard_plan());
    let _held =
        dirust_core::journal::lock::ApplyLock::acquire(&env.data_dir().join("apply.lock")).unwrap();
    let (code, v) = json(env.cmd().args(["--json", "apply"]).arg(&plan).arg("--yes"));
    assert_eq!(code, 1);
    assert_eq!(v["error"]["code"], "apply_locked");
    assert!(!moved(&env));
    assert!(!env.data_dir().join("journal.db").exists());
    assert!(no_temp_files(&env.root));
}

fn no_temp_files(dir: &Path) -> bool {
    fs::read_dir(dir).unwrap().all(|e| {
        !e.unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".dirust-tmp-")
    })
}

#[test]
fn human_output_goes_to_stdout_and_exit_codes_match() {
    let env = Env::new();
    let plan = env.write_plan(&env.standard_plan());
    let out = env
        .cmd()
        .arg("apply")
        .arg(&plan)
        .arg("--yes")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert!(!out.stdout.is_empty());
    let out = env.cmd().args(["undo", "999", "--yes"]).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("not found"));
}
