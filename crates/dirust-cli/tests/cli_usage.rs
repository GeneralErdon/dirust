#![allow(clippy::unwrap_used, clippy::expect_used)]
//! M3 `dirust usage`: JSON shape, human report and errors.

mod common;

use std::fs;
use std::path::Path;

use common::{Env, json};
use serde_json::Value;

/// A file of `kb` KiB, synced so its blocks are allocated.
fn file(env: &Env, rel: &str, kb: usize) {
    let path = env.file(rel, &vec![b'x'; kb * 1024]);
    sync(&path);
}

fn sync(path: &Path) {
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .sync_all()
        .unwrap();
}

fn src(env: &Env) -> String {
    env.src.to_string_lossy().into_owned()
}

fn usage(env: &Env, extra: &[&str]) -> Value {
    let (code, v) = json(env.cmd().args(["usage", &src(env), "--json"]).args(extra));
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["command"], "usage");
    v["data"].clone()
}

fn human(env: &Env, extra: &[&str]) -> String {
    let out = env
        .cmd()
        .args(["usage", &src(env)])
        .args(extra)
        .output()
        .unwrap();
    assert!(out.status.success());
    String::from_utf8(out.stdout).unwrap()
}

fn sample(env: &Env) {
    file(env, "app/Cargo.toml", 4);
    file(env, "app/node_modules/big.js", 300);
    file(env, "app/src/main.rs", 100);
    file(env, ".cache/x.bin", 40);
    file(env, "movie.mp4", 600);
}

#[test]
fn json_has_every_documented_key() {
    let env = Env::new();
    sample(&env);
    let d = usage(&env, &[]);
    for key in [
        "source",
        "depth",
        "top",
        "totals",
        "overhead_bytes",
        "own_bytes",
        "categories",
        "largest_folders",
        "largest_files",
        "tree",
        "smaller",
        "not_counted",
    ] {
        assert!(d.get(key).is_some(), "missing {key}: {d}");
    }
    assert_eq!(d["depth"], 2);
    assert_eq!(d["top"], 10);
    assert_eq!(d["totals"]["files"], 5);
    assert_eq!(d["totals"]["folders"], 4);
    assert_eq!(d["categories"][0]["category"], "video");
    assert_eq!(d["largest_files"][0]["path"], "movie.mp4");
    assert_eq!(d["largest_files"][1]["path"], "app/node_modules/big.js");
    let tree: Vec<&str> = d["tree"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["path"].as_str().unwrap())
        .collect();
    assert_eq!(tree, ["app", "app/node_modules", "app/src", ".cache"]);
    assert!(d["tree"][0]["smaller"].is_object());
    assert!(d["tree"][1].get("smaller").is_none(), "beyond the depth");
    assert_eq!(d["not_counted"]["unreadable"]["count"], 0);
}

#[test]
fn depth_and_top_are_respected() {
    let env = Env::new();
    sample(&env);
    let d = usage(&env, &["--depth", "0", "--top", "1"]);
    assert_eq!(d["tree"].as_array().unwrap().len(), 0);
    assert!(d["smaller"].is_null() || d.get("smaller").is_none());
    assert_eq!(d["largest_files"].as_array().unwrap().len(), 1);
    for bad in [["--depth", "101"], ["--top", "0"], ["--top", "1001"]] {
        let (code, v) = json(env.cmd().args(["usage", &src(&env), "--json"]).args(bad));
        assert_eq!((code, &v["error"]["code"]), (2, &"usage_error".into()));
        assert_eq!(v["command"], "usage");
    }
}

#[test]
fn json_stays_small_for_many_folders() {
    let env = Env::new();
    for i in 0..3000 {
        fs::create_dir(env.src.join(format!("folder number {i}"))).unwrap();
    }
    let d = usage(&env, &[]);
    assert!(d.to_string().len() < 8 * 1024);
    let shown = d["tree"].as_array().unwrap().len() as u64;
    assert_eq!(shown + d["smaller"]["folders"].as_u64().unwrap(), 3000);
}

#[test]
fn human_report() {
    let env = Env::new();
    sample(&env);
    let out = human(&env, &[]);
    for text in [
        "5 file(s)",
        "app/",
        "  node_modules/",
        "█",
        "%",
        "categories:",
        "largest folders:",
        "largest files:",
        "movie.mp4",
    ] {
        assert!(out.contains(text), "missing {text:?} in:\n{out}");
    }
    assert!(!out.contains("not counted"), "{out}");
}

#[test]
fn empty_folder() {
    let env = Env::new();
    let out = human(&env, &[]);
    assert!(out.contains("0 file(s)"), "{out}");
    assert!(!out.contains("NaN"), "{out}");
    assert!(!out.contains("largest"), "{out}");
    assert_eq!(usage(&env, &[])["totals"]["files"], 0);
}

#[test]
fn works_with_a_broken_config_and_ignores_exclude() {
    let env = Env::new();
    file(&env, "node_modules/a.js", 8);
    env.write_config("this is not toml [");
    assert_eq!(usage(&env, &[])["totals"]["files"], 1);
    assert!(!env.data_dir().exists(), "usage writes nothing");
}

#[test]
fn errors() {
    let env = Env::new();
    file(&env, "f.txt", 1);
    for name in ["nope", "f.txt"] {
        let path = env.src.join(name);
        let (code, v) = json(env.cmd().arg("usage").arg(&path).arg("--json"));
        assert_eq!((code, &v["error"]["code"]), (1, &"not_found".into()));
    }
    let (code, _) = json(env.cmd().args(["usage", "--json"]));
    assert_eq!(code, 2);
}

#[cfg(unix)]
#[test]
fn names_cannot_fake_lines() {
    let env = Env::new();
    file(&env, "evil\n99 GiB  100%\u{1b}[31m/a\nb.bin", 64);
    let out = human(&env, &[]);
    assert!(!out.contains('\u{1b}'));
    assert!(!out.lines().any(|l| l.starts_with("99 GiB")), "{out}");
}

#[cfg(unix)]
#[test]
fn unreadable_folders_are_said_and_exit_is_zero() {
    use std::os::unix::fs::PermissionsExt;
    let env = Env::new();
    file(&env, "locked/a.bin", 4);
    let locked = env.src.join("locked");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    let is_root = fs::read_dir(&locked).is_ok();
    let out = human(&env, &[]);
    let d = usage(&env, &[]);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    if is_root {
        return;
    }
    let header = out.lines().next().unwrap();
    assert!(header.contains("at least"), "{out}");
    assert!(out.lines().nth(1).unwrap().contains("not counted"), "{out}");
    assert!(out.contains("locked"), "{out}");
    assert_eq!(d["not_counted"]["unreadable"]["paths"][0], "locked");
}

#[cfg(unix)]
#[test]
fn hard_links_counted_elsewhere_are_said() {
    let env = Env::new();
    file(&env, "a.bin", 64);
    assert!(!human(&env, &[]).contains("hard link"));
    fs::create_dir(env.src.join("copy")).unwrap();
    fs::hard_link(env.src.join("a.bin"), env.src.join("copy/a.bin")).unwrap();
    let out = human(&env, &[]);
    assert!(out.contains("1 more hard link(s)"), "{out}");
}

#[cfg(unix)]
#[test]
fn names_cannot_reorder_the_line() {
    let env = Env::new();
    file(&env, "photo\u{202e}gpj.exe", 64);
    let out = human(&env, &[]);
    assert!(!out.contains('\u{202e}'), "{out}");
}
