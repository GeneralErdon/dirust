#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::fs;
use std::path::PathBuf;

use common::{Env, json};
use serde_json::Value;

fn organize(env: &Env) -> assert_cmd::Command {
    let mut cmd = env.cmd();
    cmd.args(["--json", "organize"]).arg(&env.src);
    cmd
}

fn is_year_month(path: &str) -> bool {
    let b = path.as_bytes();
    b.len() > 8
        && b[..4].iter().all(u8::is_ascii_digit)
        && b[4] == b'/'
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[7] == b'-'
}

#[test]
fn organize_without_dir_is_usage_error() {
    let env = Env::new();
    let (code, v) = json(env.cmd().args(["organize", "--json"]));
    assert_eq!(code, 2, "{v}");
    assert_eq!(v["error"]["code"], "usage_error");
    assert_eq!(v["command"], "organize");
}

#[test]
fn dry_run_json_is_compact() {
    let env = Env::new();
    for i in 0..200 {
        env.file(&format!("img{i:03}.jpg"), b"i");
    }
    for i in 0..5 {
        env.file(&format!("doc{i}.pdf"), b"d");
    }
    let out = organize(&env).arg("--dry-run").output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stdout.len() < 4096, "{} bytes", out.stdout.len());
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    let d = &v["data"];
    assert_eq!(d["totals"]["moves"], 205);
    assert_eq!(d["totals"]["create_dirs"], 2);
    assert_eq!(d["folders"][0]["path"], "Images");
    assert_eq!(d["folders"][0]["examples"].as_array().unwrap().len(), 3);
    assert_eq!(d["dry_run"], true);
    assert_eq!(d["template"], "by-type");
    assert_eq!(d["folder_language"], "en");
    assert!(d["result"].is_null());
    assert!(d.get("actions").is_none());
    assert!(env.src.join("img000.jpg").exists());
}

#[test]
fn detail_includes_actions() {
    let env = Env::new();
    for i in 0..200 {
        env.file(&format!("img{i:03}.jpg"), b"i");
    }
    for i in 0..5 {
        env.file(&format!("doc{i}.pdf"), b"d");
    }
    let (code, v) = json(organize(&env).args(["--dry-run", "--detail"]));
    assert_eq!(code, 0);
    let actions = v["data"]["actions"].as_array().unwrap();
    assert_eq!(actions.len(), 207);
    assert_eq!(
        actions.iter().filter(|a| a["op"] == "create_dir").count(),
        2
    );
}

#[test]
fn uses_default_template_from_config() {
    let env = Env::new();
    env.write_config("default_template = \"by-date\"\n");
    env.file("a.pdf", b"a");
    let (code, v) = json(organize(&env).arg("--dry-run"));
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["data"]["template"], "by-date");
    let path = v["data"]["folders"][0]["path"].as_str().unwrap();
    assert!(is_year_month(path), "{path}");
}

#[test]
fn folder_lang_flag_beats_config() {
    let env = Env::new();
    env.write_config("folder_language = \"es\"\n");
    env.file("a.jpg", b"a");
    let (_, v) = json(organize(&env).args(["--dry-run", "--folder-lang", "en"]));
    assert_eq!(v["data"]["folders"][0]["path"], "Images");
    let (_, v) = json(organize(&env).arg("--dry-run"));
    assert_eq!(v["data"]["folders"][0]["path"], "Imágenes");
    assert_eq!(v["data"]["folder_language"], "es");
}

#[test]
fn default_dest_from_config() {
    let env = Env::new();
    let out = env.base.join("out");
    fs::create_dir(&out).unwrap();
    env.write_config(&format!("default_dest = {:?}\n", out.to_str().unwrap()));
    env.file("a.jpg", b"a");
    let (code, v) = json(organize(&env).args(["--dry-run", "--detail"]));
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["data"]["dest"], out.to_str().unwrap());
    let to = v["data"]["actions"][1]["to"].as_str().unwrap();
    assert!(PathBuf::from(to).starts_with(&out), "{to}");
}

#[test]
fn special_folders_always_listed() {
    let env = Env::new();
    let exts: Vec<String> = (0..60).map(|i| format!("e{i:02}")).collect();
    for e in &exts {
        env.file(&format!("f.{e}"), b"x");
    }
    env.file("x.zzz", b"x");
    let list = exts
        .iter()
        .map(|e| format!("{e:?}"))
        .collect::<Vec<_>>()
        .join(", ");
    let template = env.base.join("t.toml");
    fs::write(
        &template,
        format!(
            "name = \"t\"\n[[rules]]\nmatch = {{ extensions = [{list}] }}\npath = \"{{ext}}\"\n[fallback]\npath = \"misc\"\n"
        ),
    )
    .unwrap();
    let (code, v) = json(organize(&env).arg("--dry-run").arg("-t").arg(&template));
    assert_eq!(code, 0, "{v}");
    let folders = v["data"]["folders"].as_array().unwrap();
    assert_eq!(folders.len(), 50);
    let misc = folders
        .iter()
        .find(|f| f["path"] == "misc")
        .expect("misc listed");
    assert_eq!(misc["special"], true);
    assert_eq!(v["data"]["folders_truncated"], 11);
}

#[test]
fn human_preview_respects_list_threshold() {
    let env = Env::new();
    for name in ["a.jpg", "b.jpg", "c.pdf"] {
        env.file(name, b"x");
    }
    let out = env
        .cmd()
        .arg("organize")
        .arg(&env.src)
        .arg("--dry-run")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        text.lines().filter(|l| l.starts_with("  move ")).count(),
        3,
        "{text}"
    );

    env.write_config("list_threshold = 2\n");
    let out = env
        .cmd()
        .arg("organize")
        .arg(&env.src)
        .arg("--dry-run")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(!text.lines().any(|l| l.starts_with("  move ")), "{text}");
    assert!(text.contains("Images/"), "{text}");
}

#[test]
fn root_project_is_refused() {
    let env = Env::new();
    env.file("Cargo.toml", b"[package]");
    let (code, v) = json(organize(&env).arg("--dry-run"));
    assert_eq!(code, 1);
    assert_eq!(v["error"]["code"], "root_is_project");
    assert_eq!(v["error"]["details"]["marker"], "Cargo.toml");
}

#[test]
fn missing_source_is_not_found() {
    let env = Env::new();
    let (code, v) = json(
        env.cmd()
            .args(["--json", "organize"])
            .arg(env.base.join("nope")),
    );
    assert_eq!(code, 1);
    assert_eq!(v["error"]["code"], "not_found");
}

#[test]
fn exit_3_plan_file_is_applied_by_apply() {
    let env = Env::new();
    env.file("a.jpg", b"a");
    env.file("b.pdf", b"b");
    let (code, v) = json(&mut organize(&env));
    assert_eq!(code, 3, "{v}");
    assert_eq!(v["error"]["code"], "confirmation_required");
    let details = &v["error"]["details"];
    assert_eq!(details["totals"]["moves"], 2);
    let plan_file = details["plan_file"].as_str().unwrap();
    assert!(PathBuf::from(plan_file).is_file());
    assert!(env.src.join("a.jpg").exists());

    let (code, v) = json(env.cmd().args(["--json", "apply", plan_file, "--yes"]));
    assert_eq!(code, 0, "{v}");
    assert!(env.src.join("Images/a.jpg").is_file());
    assert!(env.src.join("Documents/b.pdf").is_file());
}

#[test]
fn yes_applies_and_reports_result() {
    let env = Env::new();
    env.file("a.jpg", b"a");
    let (code, v) = json(organize(&env).arg("--yes"));
    assert_eq!(code, 0, "{v}");
    assert!(
        v["data"]["result"]["operation_id"].as_i64().is_some(),
        "{v}"
    );
    assert_eq!(v["data"]["result"]["done"], 2);
    assert!(env.src.join("Images/a.jpg").is_file());

    let (code, v) = json(organize(&env).arg("--yes"));
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["data"]["totals"]["moves"], 0);
    assert!(v["data"]["result"].is_null());

    let (code, v) = json(env.cmd().args(["--json", "undo", "--yes"]));
    assert_eq!(code, 0, "{v}");
    assert!(env.src.join("a.jpg").is_file());
    assert!(!env.src.join("Images").exists());
}

#[test]
fn plan_out_refuses_to_overwrite() {
    let env = Env::new();
    env.file("a.jpg", b"a");
    let out = env.base.join("plan.json");
    let (code, v) = json(organize(&env).arg("--plan-out").arg(&out));
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["data"]["plan_file"], out.to_str().unwrap());
    assert!(out.is_file());
    assert!(env.src.join("a.jpg").exists());
    let (code, v) = json(organize(&env).arg("--plan-out").arg(&out));
    assert_eq!(code, 1);
    assert_eq!(v["error"]["code"], "plan_out_exists");
}

#[test]
fn missing_required_variable() {
    let env = Env::new();
    env.file("a.jpg", b"a");
    let (code, v) = json(organize(&env).args(["--dry-run", "-t", "photos-trip"]));
    assert_eq!(code, 2, "{v}");
    assert_eq!(v["error"]["code"], "missing_variable");
    assert_eq!(v["error"]["details"]["variables"][0]["name"], "event");
    let (code, v) =
        json(organize(&env).args(["--dry-run", "-t", "photos-trip", "--set", "event=Rome"]));
    assert_eq!(code, 0, "{v}");
    let path = v["data"]["folders"][0]["path"].as_str().unwrap();
    assert!(path.contains("/Rome/"), "{path}");
}

#[test]
fn unknown_set_key() {
    let env = Env::new();
    let (code, v) = json(organize(&env).args(["--dry-run", "--set", "nope=1"]));
    assert_eq!(code, 2);
    assert_eq!(v["error"]["code"], "unknown_variable");
    let (code, v) = json(organize(&env).args(["--dry-run", "--set", "novalue"]));
    assert_eq!(code, 2);
    assert_eq!(v["error"]["code"], "usage_error");
}

#[test]
fn missing_dest_is_reported() {
    let env = Env::new();
    let (code, v) = json(
        organize(&env)
            .arg("--dry-run")
            .arg("--dest")
            .arg(env.base.join("nope")),
    );
    assert_eq!(code, 1);
    assert_eq!(v["error"]["code"], "dest_not_found");
}

#[test]
fn unknown_template_lists_available() {
    let env = Env::new();
    let (code, v) = json(organize(&env).args(["--dry-run", "-t", "nope"]));
    assert_eq!(code, 1);
    assert_eq!(v["error"]["code"], "template_not_found");
    assert!(v["error"]["details"]["available"].as_array().unwrap().len() >= 6);
}

#[test]
fn skips_do_not_change_exit_code() {
    let env = Env::new();
    for i in 0..3 {
        env.file(&format!("n{i}.txt"), b"t");
    }
    let (code, v) = json(organize(&env).args(["-t", "photos", "--yes"]));
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["data"]["skipped"]["by_reason"]["no_rule"], 3);
    assert_eq!(v["data"]["skipped"]["no_rule_extensions"]["txt"], 3);
    assert_eq!(v["data"]["totals"]["moves"], 0);
}

#[test]
fn invalid_template_file() {
    let env = Env::new();
    let bad = env.base.join("bad.toml");
    fs::write(
        &bad,
        "name = \"b\"\n[[rules]]\nmatch = { glob = \"[a\" }\npath = \"x\"\n",
    )
    .unwrap();
    let (code, v) = json(organize(&env).arg("--dry-run").arg("-t").arg(&bad));
    assert_eq!(code, 1);
    assert_eq!(v["error"]["code"], "template_invalid");
    assert_eq!(v["error"]["details"]["issues"][0]["code"], "invalid_glob");
}

#[test]
fn invalid_exclude_is_usage_error() {
    let env = Env::new();
    let (code, v) = json(organize(&env).args(["--dry-run", "--exclude", "[a"]));
    assert_eq!(code, 2);
    assert_eq!(v["error"]["code"], "usage_error");
}

#[test]
fn recursive_reports_sources_and_removed_dirs() {
    let env = Env::new();
    env.file("old/a.jpg", b"a");
    env.file("old/b.jpg", b"b");
    let (code, v) = json(organize(&env).args(["--dry-run", "-R"]));
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["data"]["recursive"], true);
    assert_eq!(v["data"]["sources"][0]["path"], "old");
    assert_eq!(v["data"]["sources"][0]["files"], 2);
    assert_eq!(v["data"]["removed_dirs"]["total"], 1);
    assert_eq!(v["data"]["removed_dirs"]["examples"][0], "old");
}

#[test]
fn many_special_folders_keep_json_compact() {
    let env = Env::new();
    // The trailing dot is trimmed by sanitization, so every folder is
    // special; the names stay valid on every OS.
    for i in 0..300 {
        env.file(&format!("a{i}.txt"), b"x");
    }
    let template = env.base.join("stem.toml");
    fs::write(
        &template,
        "name = \"stem\"\n[[rules]]\npath = \"{stem}.\"\n",
    )
    .unwrap();
    let out = organize(&env)
        .arg("--dry-run")
        .arg("-t")
        .arg(&template)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["data"]["folders"].as_array().unwrap().len(), 50);
    assert_eq!(v["data"]["folders_truncated"], 250);
    assert!(v["data"]["folders"][0]["special"].as_bool().unwrap());
    assert!(out.stdout.len() < 16 * 1024, "{} bytes", out.stdout.len());
}
