#![allow(clippy::unwrap_used, clippy::expect_used)]
//! M2b `organize`: leftovers, assignments, hand placements, rule counts.

mod common;

use std::fs;
use std::path::{Path, PathBuf};

use common::{Env, json};
use serde_json::Value;

/// A template with an image rule only: everything else is a leftover.
const IMAGES_ONLY: &str = r#"
name = "images-only"
[[rules]]
match = { category = "image" }
path = "Images"
"#;

/// A template with an image rule and a rule that never matches anything here.
const TWO_RULES: &str = r#"
name = "two-rules"
[[rules]]
match = { category = "image" }
path = "Images"
[[rules]]
match = { category = "video" }
path = "Videos"
"#;

fn template(env: &Env, text: &str) -> String {
    let path = env.base.join("t.toml");
    fs::write(&path, text).unwrap();
    path.to_string_lossy().into_owned()
}

fn src(env: &Env) -> String {
    env.src.to_string_lossy().into_owned()
}

fn assign_file(env: &Env, text: &str) -> String {
    let path = env.base.join("assign.json");
    fs::write(&path, text).unwrap();
    path.to_string_lossy().into_owned()
}

fn leftover_paths(v: &Value) -> Vec<String> {
    v["data"]["leftovers"]["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["path"].as_str().unwrap().to_owned())
        .collect()
}

/// The single file directly inside `dir`'s only subfolder chain, wherever
/// a template put it.
fn find_file(root: &Path, name: &str) -> Option<PathBuf> {
    for entry in fs::read_dir(root).ok()? {
        let path = entry.ok()?.path();
        if path.is_dir() {
            if let Some(found) = find_file(&path, name) {
                return Some(found);
            }
        } else if path.file_name().is_some_and(|n| n == name) {
            return Some(path);
        }
    }
    None
}

#[test]
fn leftovers_are_listed_relative_and_sorted() {
    let env = Env::new();
    env.file("b.txt", b"b");
    env.file("a doc.pdf", b"a");
    env.file("sub/c.txt", b"c");
    env.file("pic.jpg", b"j");
    let t = template(&env, IMAGES_ONLY);
    let (code, v) = json(env.cmd().args([
        "organize",
        &src(&env),
        "-t",
        &t,
        "-R",
        "--leftovers",
        "--dry-run",
        "--json",
    ]));
    assert_eq!(code, 0, "{v}");
    assert_eq!(leftover_paths(&v), ["a doc.pdf", "b.txt", "sub/c.txt"]);
    let l = &v["data"]["leftovers"];
    assert_eq!(l["total"], 3);
    assert_eq!(l["truncated"], 0);
    assert_eq!(l["unassignable"], 0);
    let first = &l["files"][0];
    assert_eq!(first["reason"], "no_rule");
    assert_eq!(first["category"], "document");
    assert_eq!(first["size"], 1);
}

#[test]
fn leftovers_absent_without_flag() {
    let env = Env::new();
    env.file("b.txt", b"b");
    let t = template(&env, IMAGES_ONLY);
    let (_, v) = json(
        env.cmd()
            .args(["organize", &src(&env), "-t", &t, "--dry-run", "--json"]),
    );
    assert!(v["data"].get("leftovers").is_none(), "{v}");
}

#[test]
fn leftovers_cap_and_truncated() {
    let env = Env::new();
    for i in 0..600 {
        env.file(&format!("f{i:03}.txt"), b"x");
    }
    let t = template(&env, IMAGES_ONLY);
    let (code, v) = json(env.cmd().args([
        "organize",
        &src(&env),
        "-t",
        &t,
        "--leftovers",
        "--dry-run",
        "--json",
    ]));
    assert_eq!(code, 0);
    let l = &v["data"]["leftovers"];
    assert_eq!(l["total"], 600);
    assert_eq!(l["files"].as_array().unwrap().len(), 500);
    assert_eq!(l["truncated"], 100);
    assert_eq!(leftover_paths(&v)[0], "f000.txt");
}

#[test]
fn assign_from_file_and_stdin() {
    let env = Env::new();
    env.file("note.txt", b"n");
    env.file("pic.jpg", b"j");
    let t = template(&env, IMAGES_ONLY);
    let body = r#"{"version": 1, "assign": {"note.txt": "Work/Notes"}}"#;

    let a = assign_file(&env, body);
    let (code, v) = json(env.cmd().args([
        "organize",
        &src(&env),
        "-t",
        &t,
        "--assign",
        &a,
        "--dry-run",
        "--json",
    ]));
    assert_eq!(code, 0, "{v}");
    let assigned = &v["data"]["assigned"];
    assert_eq!(assigned["total"], 1);
    assert_eq!(assigned["planned"], 1);
    assert_eq!(assigned["skipped_total"], 0);
    let folders: Vec<&str> = v["data"]["folders"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["path"].as_str().unwrap())
        .collect();
    assert!(folders.contains(&"Work/Notes"), "{folders:?}");

    let (code, v) = json(
        env.cmd()
            .args([
                "organize",
                &src(&env),
                "-t",
                &t,
                "--assign",
                "-",
                "--dry-run",
                "--json",
            ])
            .write_stdin(body),
    );
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["data"]["assigned"]["planned"], 1);
}

#[test]
fn invalid_assignments_exit_2_with_issues() {
    let env = Env::new();
    env.file("note.txt", b"n");
    let t = template(&env, IMAGES_ONLY);
    let a = assign_file(
        &env,
        r#"{"version": 1, "assign": {"missing.txt": "A", "./note.txt": "B"}}"#,
    );
    let (code, v) = json(env.cmd().args([
        "organize",
        &src(&env),
        "-t",
        &t,
        "--assign",
        &a,
        "--dry-run",
        "--json",
    ]));
    assert_eq!(code, 2, "{v}");
    assert_eq!(v["error"]["code"], "invalid_assignments");
    let issues = v["error"]["details"]["issues"].as_array().unwrap();
    assert_eq!(issues.len(), 2, "{issues:?}");
    assert!(issues.iter().all(|i| i["code"] == "not_found"));
}

#[test]
fn assign_file_missing_is_io_error() {
    let env = Env::new();
    let t = template(&env, IMAGES_ONLY);
    let missing = env.base.join("nope.json");
    let (code, v) = json(env.cmd().args([
        "organize",
        &src(&env),
        "-t",
        &t,
        "--assign",
        &missing.to_string_lossy(),
        "--dry-run",
        "--json",
    ]));
    assert_ne!(code, 0);
    assert_eq!(v["error"]["code"], "io_error", "{v}");
}

#[test]
fn assign_directory_is_syntax_issue() {
    let env = Env::new();
    let t = template(&env, IMAGES_ONLY);
    let (code, v) = json(env.cmd().args([
        "organize",
        &src(&env),
        "-t",
        &t,
        "--assign",
        &env.base.join("cfg").to_string_lossy(),
        "--dry-run",
        "--json",
    ]));
    assert_eq!(code, 2, "{v}");
    assert_eq!(v["error"]["code"], "invalid_assignments");
    assert_eq!(v["error"]["details"]["issues"][0]["code"], "syntax");
}

#[test]
fn oversized_assign_is_syntax_issue() {
    let env = Env::new();
    let t = template(&env, IMAGES_ONLY);
    let big = format!(
        r#"{{"version": 1, "assign": {{}}, "pad": "{}"}}"#,
        "x".repeat(1 << 20)
    );
    let (code, v) = json(
        env.cmd()
            .args([
                "organize",
                &src(&env),
                "-t",
                &t,
                "--assign",
                "-",
                "--dry-run",
                "--json",
            ])
            .write_stdin(big),
    );
    assert_eq!(code, 2, "{v}");
    assert_eq!(v["error"]["details"]["issues"][0]["code"], "syntax");
}

/// Organize with `--assign` overriding `a.jpg` to `Memories/X`, applied.
fn place_by_hand(env: &Env) {
    env.file("a.jpg", b"jpeg");
    env.file("b.jpg", b"jpeg2");
    let a = assign_file(env, r#"{"version": 1, "assign": {"a.jpg": "Memories/X"}}"#);
    let (code, v) = json(env.cmd().args([
        "organize",
        &src(env),
        "-t",
        "by-date",
        "--assign",
        &a,
        "--yes",
        "--json",
    ]));
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["data"]["assigned"]["overrides"], 1, "{v}");
    assert!(env.src.join("Memories/X/a.jpg").is_file());
}

#[test]
fn override_survives_recursive_rerun() {
    let env = Env::new();
    place_by_hand(&env);
    let (code, v) = json(env.cmd().args([
        "organize",
        &src(&env),
        "-t",
        "by-date",
        "-R",
        "--yes",
        "--json",
    ]));
    assert!(code == 0, "{v}");
    assert!(env.src.join("Memories/X/a.jpg").is_file());
    assert_eq!(v["data"]["skipped"]["by_reason"]["hand_placed"], 1, "{v}");
}

#[test]
fn undo_releases_hand_placed() {
    let env = Env::new();
    place_by_hand(&env);
    let (code, v) = json(env.cmd().args(["undo", "--yes", "--json"]));
    assert_eq!(code, 0, "{v}");
    assert!(env.src.join("a.jpg").is_file());
    // Put it back by hand; rename keeps size and mtime, so only a deleted
    // pin explains a missing `hand_placed`.
    fs::create_dir_all(env.src.join("Memories/X")).unwrap();
    fs::rename(env.src.join("a.jpg"), env.src.join("Memories/X/a.jpg")).unwrap();
    let (code, v) = json(env.cmd().args([
        "organize",
        &src(&env),
        "-t",
        "by-date",
        "-R",
        "--dry-run",
        "--json",
    ]));
    assert_eq!(code, 0, "{v}");
    assert!(
        v["data"]["skipped"]["by_reason"]
            .get("hand_placed")
            .is_none(),
        "{v}"
    );
}

#[test]
fn include_hand_placed_flag() {
    let env = Env::new();
    place_by_hand(&env);
    let (code, v) = json(env.cmd().args([
        "organize",
        &src(&env),
        "-t",
        "by-date",
        "-R",
        "--include-hand-placed",
        "--yes",
        "--json",
    ]));
    assert_eq!(code, 0, "{v}");
    assert!(
        v["data"]["skipped"]["by_reason"]
            .get("hand_placed")
            .is_none(),
        "{v}"
    );
    assert!(!env.src.join("Memories/X/a.jpg").exists());
    assert!(find_file(&env.src, "a.jpg").is_some());
}

#[test]
fn dry_run_works_on_v1_journal() {
    let env = Env::new();
    env.file("a.jpg", b"jpeg");
    let (code, _) = json(env.cmd().args(["organize", &src(&env), "--yes", "--json"]));
    assert_eq!(code, 0);
    // Turn the journal back into schema v1.
    let journal = env.data_dir().join("journal.db");
    {
        let conn = rusqlite::Connection::open(&journal).unwrap();
        conn.execute_batch(
            "DROP TABLE pins; ALTER TABLE actions DROP COLUMN dir_mode; PRAGMA user_version = 1;",
        )
        .unwrap();
    }
    env.file("b.jpg", b"jpeg");
    let (code, v) = json(
        env.cmd()
            .args(["organize", &src(&env), "--dry-run", "--json"]),
    );
    assert_eq!(code, 0, "{v}");
    // A real run migrates it and keeps working.
    let (code, v) = json(env.cmd().args(["organize", &src(&env), "--yes", "--json"]));
    assert_eq!(code, 0, "{v}");
}

#[test]
fn zero_match_rule_warns() {
    let env = Env::new();
    env.file("pic.jpg", b"j");
    let t = template(&env, TWO_RULES);
    let out = env
        .cmd()
        .args(["organize", &src(&env), "-t", &t, "--dry-run"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(text.contains("rule 1 matched 0 files"), "{text}");
    assert!(!text.contains("rule 0 matched 0 files"), "{text}");
}

#[test]
fn rules_counts_in_json() {
    let env = Env::new();
    env.file("pic.jpg", b"j");
    env.file("pic2.png", b"p");
    let t = template(&env, TWO_RULES);
    let (code, v) = json(
        env.cmd()
            .args(["organize", &src(&env), "-t", &t, "--dry-run", "--json"]),
    );
    assert_eq!(code, 0);
    assert_eq!(
        v["data"]["rules"],
        serde_json::json!([{"index": 0, "files": 2}, {"index": 1, "files": 0}])
    );
}

#[cfg(unix)]
mod interactive {
    use super::*;
    use common::{pty_or_skip, pty_run};

    #[test]
    fn assign_plan_is_never_auto_approved() {
        let env = Env::new();
        env.file("a.jpg", b"jpeg");
        env.write_config("auto_approve = true\n");
        let a = assign_file(&env, r#"{"version": 1, "assign": {"a.jpg": "Memories/X"}}"#);
        let r = pty_or_skip!(pty_run(
            &env,
            &["organize", &src(&env), "-t", "by-date", "--assign", &a],
            "n\n"
        ));
        assert!(r.prompted, "auto_approve applied a pinned plan: {}", r.out);
        assert!(env.src.join("a.jpg").is_file());
    }

    #[test]
    fn apply_of_pinned_plan_asks() {
        let env = Env::new();
        env.file("a.jpg", b"jpeg");
        let a = assign_file(&env, r#"{"version": 1, "assign": {"a.jpg": "Memories/X"}}"#);
        let plan = env.base.join("plan.json");
        let (code, v) = json(env.cmd().args([
            "organize",
            &src(&env),
            "-t",
            "by-date",
            "--assign",
            &a,
            "--plan-out",
            &plan.to_string_lossy(),
            "--json",
        ]));
        assert_eq!(code, 0, "{v}");
        env.write_config("auto_approve = true\n");
        let r = pty_or_skip!(pty_run(&env, &["apply", &plan.to_string_lossy()], "n\n"));
        assert!(r.prompted, "auto_approve applied a pinned plan: {}", r.out);
        assert!(env.src.join("a.jpg").is_file());
    }

    #[test]
    fn assign_dash_with_tty_is_usage_error() {
        let env = Env::new();
        env.file("a.jpg", b"jpeg");
        let r = pty_or_skip!(pty_run(
            &env,
            &["organize", &src(&env), "--assign", "-", "--dry-run"],
            "NONE"
        ));
        assert_eq!(r.code, Some(2), "{}", r.out);
        assert!(r.out.contains("--assign -"), "{}", r.out);
    }
}

#[cfg(unix)]
#[test]
fn file_names_cannot_send_escape_sequences_to_the_terminal() {
    let env = Env::new();
    env.file("evil\u{1b}[31m.txt", b"x");
    let t = template(&env, IMAGES_ONLY);
    let out = env
        .cmd()
        .args(["organize", &src(&env), "-t", &t, "--leftovers", "--dry-run"])
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("evil\u{fffd}[31m.txt"), "{text}");
    assert!(!text.contains('\u{1b}'));
}

/// A person without `--json` sees every problem, not only their number.
#[test]
fn human_output_lists_assignment_problems() {
    let env = Env::new();
    env.file("note.txt", b"n");
    let a = assign_file(
        &env,
        r#"{"version": 1, "assign": {"missing.txt": "A", "note.txt": "../y"}}"#,
    );
    let out = env
        .cmd()
        .args(["organize", &src(&env), "--assign", &a, "--dry-run"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let text = String::from_utf8(out.stderr).unwrap();
    for part in ["missing.txt", "not_found", "../y", "invalid_target"] {
        assert!(text.contains(part), "{part}: {text}");
    }
}

/// A name with line breaks must not fake lines of the approval preview, and
/// errors are as clean as normal output.
#[cfg(unix)]
#[test]
fn file_names_cannot_fake_preview_lines_or_reach_error_output() {
    let env = Env::new();
    env.file("a\r\n0 file(s) to move\u{1b}[31m.jpg", b"x");
    let out = env
        .cmd()
        .args(["organize", &src(&env), "--dry-run"])
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(
        !text.lines().any(|l| l.starts_with("0 file(s) to move")),
        "{text}"
    );
    assert!(!text.contains('\r'));
    let out = env
        .cmd()
        .args(["organize", "/no/such\u{1b}[31m"])
        .output()
        .unwrap();
    assert!(!out.stderr.contains(&0x1b));
}

/// A run that is not approved leaves the journal's hand placements alone.
#[test]
fn unapproved_run_does_not_prune_pins() {
    let env = Env::new();
    place_by_hand(&env);
    fs::write(env.src.join("Memories/X/a.jpg"), b"edited, longer").unwrap();
    env.file("c.jpg", b"new");
    let pins = || -> i64 {
        rusqlite::Connection::open(env.data_dir().join("journal.db"))
            .unwrap()
            .query_row("SELECT count(*) FROM pins", [], |r| r.get(0))
            .unwrap()
    };
    let (code, _) = json(env.cmd().args(["organize", &src(&env), "--json"]));
    assert_eq!(code, 3);
    assert_eq!(pins(), 1);
    let (code, _) = json(env.cmd().args(["organize", &src(&env), "--yes", "--json"]));
    assert_eq!(code, 0);
    assert_eq!(pins(), 0);
}
