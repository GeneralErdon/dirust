#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::fs;

use common::{Env, json};
use dirust_core::fsops::{FileSystem, RealFs};
use dirust_core::plan::{Action, OperationKind, PLAN_FORMAT_VERSION, Plan};

/// Apply one small plan with `--yes`, so `undo` has something to revert.
fn one_applied_op(env: &Env) {
    let from = env.file("a.txt", b"alpha");
    let sorted = env.src.join("sorted");
    let plan = Plan {
        format_version: PLAN_FORMAT_VERSION,
        kind: OperationKind::Organize,
        roots: vec![env.src.clone()],
        dest: Some(sorted.clone()),
        undo_of: None,
        actions: vec![
            Action::CreateDir {
                path: sorted.clone(),
            },
            Action::Move {
                stamp: RealFs.entry(&from).unwrap().1,
                from,
                to: sorted.join("a.txt"),
                pinned: false,
            },
        ],
    };
    let path = env.base.join("plan.json");
    fs::write(&path, plan.to_json().unwrap()).unwrap();
    let (code, v) = json(env.cmd().args(["--json", "apply"]).arg(&path).arg("--yes"));
    assert_eq!(code, 0, "{v}");
}

#[test]
fn auto_approve_is_ignored_without_a_terminal() {
    let env = Env::new();
    one_applied_op(&env);
    env.write_config("auto_approve = true\n");
    let (code, v) = json(env.cmd().args(["--json", "undo"]));
    assert_eq!(code, 3, "{v}");
    assert_eq!(v["error"]["code"], "confirmation_required");
    assert!(env.src.join("sorted/a.txt").exists());
    let (code, h) = json(env.cmd().args(["--json", "history"]));
    assert_eq!(code, 0);
    assert!(h["data"]["operations"][0]["undone_by"].is_null(), "{h}");
}

#[test]
fn invalid_config_fails_clearly() {
    let env = Env::new();
    env.write_config("colour = 1\n");
    let (code, v) = json(env.cmd().args(["--json", "undo"]));
    assert_eq!(code, 1, "{v}");
    assert_eq!(v["error"]["code"], "config_invalid");
    assert!(
        v["error"]["message"].as_str().unwrap().contains("colour"),
        "{v}"
    );
    assert_eq!(v["error"]["details"]["key"], "colour");
    let (code, _) = json(env.cmd().args(["--json", "history"]));
    assert_eq!(code, 0);
}

#[test]
fn confirmation_hint_mentions_only_real_flags() {
    let env = Env::new();
    one_applied_op(&env);
    let out = env.cmd().arg("undo").output().unwrap();
    assert_eq!(out.status.code(), Some(3));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("--yes"), "{stderr}");
    assert!(!stderr.contains("--plan-out"), "{stderr}");
}

#[test]
fn set_then_get_round_trip() {
    let env = Env::new();
    let (code, v) = json(
        env.cmd()
            .args(["--json", "config", "set", "folder_language", "es"]),
    );
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["command"], "config set");
    assert_eq!(v["data"]["value"], "es");
    let (code, v) = json(
        env.cmd()
            .args(["config", "get", "folder_language", "--json"]),
    );
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["data"]["key"], "folder_language");
    assert_eq!(v["data"]["value"], "es");
}

#[test]
fn set_rejects_bad_value() {
    let env = Env::new();
    let (code, v) = json(
        env.cmd()
            .args(["--json", "config", "set", "list_threshold", "abc"]),
    );
    assert_eq!(code, 1, "{v}");
    assert_eq!(v["error"]["code"], "config_invalid");
}

#[test]
fn agent_cannot_enable_auto_approve() {
    let env = Env::new();
    let (code, v) = json(
        env.cmd()
            .args(["--json", "config", "set", "auto_approve", "true"]),
    );
    assert_eq!(code, 3, "{v}");
    assert_eq!(v["error"]["code"], "confirmation_required");
    let (_, v) = json(env.cmd().args(["--json", "config", "get", "auto_approve"]));
    assert_eq!(v["data"]["value"], false);
    let (code, v) = json(
        env.cmd()
            .args(["--json", "config", "set", "auto_approve", "false"]),
    );
    assert_eq!(code, 0, "{v}");
}

#[test]
fn config_path_points_into_config_dir() {
    let env = Env::new();
    let (code, v) = json(env.cmd().args(["--json", "config", "path"]));
    assert_eq!(code, 0);
    let path = v["data"]["path"].as_str().unwrap();
    assert!(path.ends_with("config.toml"), "{path}");
    assert!(
        path.starts_with(env.config_dir().to_str().unwrap()),
        "{path}"
    );
}

#[test]
fn config_commands_work_with_broken_config() {
    let env = Env::new();
    env.write_config("colour = 1\n");
    let (code, _) = json(env.cmd().args(["--json", "config", "path"]));
    assert_eq!(code, 0);
    let (code, v) = json(
        env.cmd()
            .args(["--json", "config", "get", "folder_language"]),
    );
    assert_eq!(code, 1);
    assert_eq!(v["error"]["code"], "config_invalid");
}

#[test]
fn booleans_ignore_case_and_uppercase_true_still_asks() {
    let env = Env::new();
    let (code, v) = json(
        env.cmd()
            .args(["--json", "config", "set", "auto_approve", "TRUE"]),
    );
    assert_eq!(code, 3, "{v}");
    let (code, v) = json(
        env.cmd()
            .args(["--json", "config", "set", "include_hidden", "True"]),
    );
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["data"]["value"], true);
}
