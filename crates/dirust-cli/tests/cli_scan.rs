#![allow(clippy::unwrap_used, clippy::expect_used)]
//! M2b `dirust scan`: the folder profile and the whole agent flow.

mod common;

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use common::{Env, json, old_file};
use serde_json::{Map, Value, json as js};

fn src(env: &Env) -> String {
    env.src.to_string_lossy().into_owned()
}

fn scan(env: &Env, extra: &[&str]) -> Value {
    let (code, v) = json(env.cmd().args(["scan", &src(env), "--json"]).args(extra));
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["command"], "scan");
    v["data"].clone()
}

fn tree(root: &Path, out: &mut BTreeSet<PathBuf>) {
    for entry in fs::read_dir(root).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            tree(&path, out);
        }
        out.insert(path);
    }
}

fn events(env: &Env) {
    for (day, event) in [
        (12, "Wedding"),
        (13, "Wedding"),
        (14, "Wedding"),
        (20, "Beach"),
        (21, "Beach"),
        (22, "Beach"),
    ] {
        env.file(
            &format!("2023-05-{day} {event}.jpg"),
            format!("{day}").as_bytes(),
        );
    }
    env.file("notes 1.txt", b"one");
    env.file("notes 2.txt", b"two");
}

#[test]
fn scan_json_shape() {
    let env = Env::new();
    events(&env);
    env.file("Old/x.jpg", b"x");
    let d = scan(&env, &[]);
    for key in [
        "source",
        "recursive",
        "totals",
        "categories",
        "extensions",
        "extensions_truncated",
        "years",
        "no_date",
        "date_sources",
        "name_shapes",
        "shapes_truncated",
        "non_utf8_names",
        "subfolders",
        "subfolders_truncated",
        "skipped",
        "budget_truncated",
    ] {
        assert!(d.get(key).is_some(), "missing {key}: {d}");
    }
    assert_eq!(d["recursive"], false);
    assert_eq!(d["totals"]["files"], 8);
    assert_eq!(d["totals"]["subfolders"], 1);
    assert_eq!(d["totals"]["hand_placed"], 0);
    assert_eq!(d["categories"].as_array().unwrap().len(), 8);
    assert_eq!(d["extensions"][0], js!({"ext": "jpg", "files": 6}));
    assert!(d["years"][0]["year"].is_string());
    let s = &d["name_shapes"][0];
    assert_eq!(s["shape"], "####-##-## {word}");
    assert_eq!(s["pattern"], "{n0:d4}-{n1:d2}-{n2:d2} {w0:a}");
    assert_eq!(s["values"][0]["distinct"], 2);
    assert_eq!(s["examples"].as_array().unwrap().len(), 3);
    assert_eq!(
        d["subfolders"][0],
        js!({"path": "Old", "files": 1, "opaque": false})
    );
    assert_eq!(d["shapes_truncated"], js!({"shapes": 0, "files": 0}));
}

#[test]
fn scan_is_read_only() {
    let env = Env::new();
    events(&env);
    let mut before = BTreeSet::new();
    tree(&env.base, &mut before);
    scan(&env, &["-R"]);
    let mut after = BTreeSet::new();
    tree(&env.base, &mut after);
    assert_eq!(before, after);
    assert!(!env.data_dir().join("journal.db").exists());
}

#[cfg(unix)]
#[test]
fn budget_holds_for_hostile_names() {
    let env = Env::new();
    for i in 0..64 {
        let name = if i < 16 && cfg!(target_os = "linux") {
            format!("{i:02}{}", "\u{1}".repeat(118))
        } else {
            format!("{i:02}{}", "d".repeat(118))
        };
        fs::create_dir(env.src.join(name)).unwrap();
    }
    for i in 0..2000usize {
        let group = i % 40;
        let word: String = [i / 676 % 26, i / 26 % 26, i % 26]
            .iter()
            .map(|n| char::from(b'a' + u8::try_from(*n).unwrap()))
            .collect();
        let name = format!(
            "{word}{}{}.txt",
            "_".repeat(group + 1),
            "q".repeat(96 - group)
        );
        old_file(&env.src.join(name), b"x");
    }
    let d = scan(&env, &[]);
    let size = serde_json::to_string(&d).unwrap().len();
    assert!(size <= 16 * 1024, "{size}");
    assert_eq!(d["budget_truncated"], true);
    // Listed and left out always add up.
    let shapes = d["name_shapes"].as_array().unwrap();
    let listed: u64 = shapes.iter().map(|s| s["files"].as_u64().unwrap()).sum();
    assert_eq!(
        listed + d["shapes_truncated"]["files"].as_u64().unwrap(),
        2000
    );
    assert_eq!(
        shapes.len() as u64 + d["shapes_truncated"]["shapes"].as_u64().unwrap(),
        40
    );
    assert_eq!(
        d["subfolders"].as_array().unwrap().len() as u64
            + d["subfolders_truncated"].as_u64().unwrap(),
        64
    );
}

#[test]
fn small_folder_is_not_truncated() {
    let env = Env::new();
    events(&env);
    assert_eq!(scan(&env, &[])["budget_truncated"], false);
}

#[test]
fn long_strings_are_cut_to_64_characters() {
    let env = Env::new();
    env.file(&format!("{}.txt", "é".repeat(100)), b"x");
    let d = scan(&env, &[]);
    let example = d["name_shapes"][0]["examples"][0].as_str().unwrap();
    assert_eq!(example.chars().count(), 64);
    assert!(example.ends_with('…'));
}

#[test]
fn no_examples_leaks_no_names() {
    let env = Env::new();
    events(&env);
    for args in [
        vec!["scan", "--no-examples", "--json"],
        vec!["scan", "--no-examples"],
    ] {
        let out = env.cmd().args(args).arg(&env.src).output().unwrap();
        assert_eq!(out.status.code(), Some(0));
        let text = String::from_utf8(out.stdout).unwrap();
        for word in ["Wedding", "Beach", "notes"] {
            assert!(!text.contains(word), "{word} leaked: {text}");
        }
        assert!(text.contains("{w0:a}"), "{text}");
    }
}

#[test]
fn scan_refuses_project_root() {
    let env = Env::new();
    fs::create_dir(env.src.join(".git")).unwrap();
    let (code, v) = json(env.cmd().args(["scan", &src(&env), "--json"]));
    assert_eq!(code, 1, "{v}");
    assert_eq!(v["error"]["code"], "root_is_project");
}

#[test]
fn scan_errors_match_organize() {
    let env = Env::new();
    let missing = env.base.join("nope").to_string_lossy().into_owned();
    let source = src(&env);
    for args in [vec![missing.as_str()], vec![&source, "--exclude", "[z"]] {
        let (scan_code, s) = json(env.cmd().args(["scan", "--json"]).args(&args));
        let (org_code, o) = json(
            env.cmd()
                .args(["organize", "--json", "--dry-run"])
                .args(&args),
        );
        assert_ne!(scan_code, 0);
        assert_eq!(scan_code, org_code);
        assert_eq!(s["error"]["code"], o["error"]["code"]);
    }
}

#[test]
fn agent_flow_round_trip() {
    let env = Env::new();
    events(&env);
    let d = scan(&env, &[]);
    let pattern = d["name_shapes"][0]["pattern"]
        .as_str()
        .unwrap()
        .replace("{w0:a}", "{event:a}");
    let template = env.base.join("t.toml");
    fs::write(
        &template,
        format!(
            "name = \"ev\"\n[[rules]]\nmatch = {{ name = \"{pattern}\" }}\npath = \"Events/{{event}}\"\n"
        ),
    )
    .unwrap();
    let t = template.to_string_lossy().into_owned();
    let source = src(&env);
    let base = ["organize", &source, "-t", &t, "--json", "--no-input"];

    let (code, v) = json(env.cmd().args(base).args(["--leftovers", "--dry-run"]));
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["data"]["rules"][0]["files"], 6);
    let left = v["data"]["leftovers"]["files"].as_array().unwrap();
    assert_eq!(left.len(), 2);
    let map: Map<String, Value> = left
        .iter()
        .map(|f| (f["path"].as_str().unwrap().to_owned(), js!("Papers/Notes")))
        .collect();
    let assign = env.base.join("assign.json");
    fs::write(&assign, js!({"version": 1, "assign": map}).to_string()).unwrap();

    let (code, v) = json(env.cmd().args(base).arg("--assign").arg(&assign));
    assert_eq!(code, 3, "{v}");
    let plan = v["error"]["details"]["plan_file"].as_str().unwrap();
    let (code, v) = json(env.cmd().args(["apply", plan, "--yes", "--json"]));
    assert_eq!(code, 0, "{v}");
    assert!(
        env.src
            .join("Events/Wedding/2023-05-12 Wedding.jpg")
            .is_file()
    );
    assert!(env.src.join("Papers/Notes/notes 1.txt").is_file());

    let (code, v) = json(
        env.cmd()
            .args(base)
            .args(["-R", "--leftovers", "--dry-run"]),
    );
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["data"]["totals"]["moves"], 0, "{v}");
    assert_eq!(v["data"]["leftovers"]["total"], 0);
    assert_eq!(v["data"]["skipped"]["by_reason"]["hand_placed"], 2);
    assert_eq!(scan(&env, &["-R"])["totals"]["hand_placed"], 2);
}

#[test]
fn human_scan_has_hint() {
    let env = Env::new();
    events(&env);
    let out = env.cmd().args(["scan", &src(&env)]).output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("Next: write a template"), "{text}");
    assert!(text.contains("--dry-run --leftovers"), "{text}");
    assert!(text.contains("{n0:d4}-{n1:d2}-{n2:d2} {w0:a}"), "{text}");
}
