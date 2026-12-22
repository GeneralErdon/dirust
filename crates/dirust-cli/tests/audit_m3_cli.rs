#![allow(clippy::unwrap_used, clippy::expect_used)]
//! M3 audit: break-it tests for `dirust usage`. They assert what
//! `2026-12-22-m3-usage-design.md` promises.

mod common;

use std::fs;

use common::{Env, json};
use serde_json::Value;

/// A file of `len` bytes, synced so its blocks are allocated.
fn file(env: &Env, rel: &str, len: usize) {
    let path = env.file(rel, &vec![b'x'; len]);
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .sync_all()
        .unwrap();
}

fn usage(env: &Env, extra: &[&str]) -> Value {
    let (code, v) = json(
        env.cmd()
            .arg("usage")
            .arg(&env.src)
            .arg("--json")
            .args(extra),
    );
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["ok"], true);
    v["data"].clone()
}

fn human(env: &Env, extra: &[&str]) -> String {
    let out = env
        .cmd()
        .arg("usage")
        .arg(&env.src)
        .args(extra)
        .output()
        .unwrap();
    assert!(out.status.success());
    String::from_utf8(out.stdout).unwrap()
}

/// The object has exactly these keys.
fn keys(v: &Value, want: &[&str]) {
    let mut got: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
    let mut want = want.to_vec();
    got.sort_unstable();
    want.sort_unstable();
    assert_eq!(got, want, "{v}");
}

fn list<'v>(v: &'v Value, key: &str) -> &'v Vec<Value> {
    v[key].as_array().unwrap()
}

#[test]
fn json_is_exactly_the_documented_shape() {
    let env = Env::new();
    file(&env, "a/b/x.mp4", 80_000);
    file(&env, "a/y.txt", 20_000);
    let d = usage(&env, &[]);
    let top = [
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
    ];
    keys(&d, &top);
    let totals = [
        "files",
        "folders",
        "other_entries",
        "hard_links",
        "disk_bytes",
        "apparent_bytes",
    ];
    keys(&d["totals"], &totals);
    for key in totals {
        assert!(d["totals"][key].is_u64(), "{key}");
    }
    assert!(d["overhead_bytes"].is_u64() && d["own_bytes"].is_u64());
    keys(&d["categories"][0], &["category", "files", "disk_bytes"]);
    keys(&d["largest_folders"][0], &["path", "disk_bytes", "files"]);
    keys(
        &d["largest_files"][0],
        &["path", "disk_bytes", "apparent_bytes"],
    );
    let row = ["path", "depth", "disk_bytes", "own_bytes", "files"];
    keys(&d["tree"][0], &[&row[..], &["smaller"]].concat());
    keys(&d["tree"][1], &row);
    keys(&d["smaller"], &["folders", "disk_bytes"]);
    keys(&d["tree"][0]["smaller"], &["folders", "disk_bytes"]);
    keys(&d["not_counted"], &["unreadable", "other_filesystems"]);
    for why in ["unreadable", "other_filesystems"] {
        keys(&d["not_counted"][why], &["count", "paths"]);
        assert!(list(&d["not_counted"][why], "paths").is_empty());
    }
    assert_eq!(d["source"], env.src.to_str().unwrap());
    assert_eq!(d["tree"][1]["path"], "a/b", "`/` on every platform");
    assert_eq!(d["largest_files"][0]["path"], "a/b/x.mp4");

    // `--depth 0`: no tree and no root `smaller`; everything else stays.
    let flat = usage(&env, &["--depth", "0"]);
    keys(
        &flat,
        &top.into_iter()
            .filter(|k| *k != "smaller")
            .collect::<Vec<_>>(),
    );
    assert!(list(&flat, "tree").is_empty());
    assert_eq!(flat["totals"], d["totals"]);
}

#[test]
fn json_numbers_add_up() {
    let env = Env::new();
    for i in 0..12 {
        file(&env, &format!("d{i}/sub/f.bin"), 5000 * (i + 1));
        file(&env, &format!("d{i}/g.txt"), 3000);
    }
    file(&env, "loose.pdf", 9000);
    let d = usage(&env, &["--top", "4"]);
    let n = |v: &Value| v.as_u64().unwrap();
    let total = n(&d["totals"]["disk_bytes"]);
    let sum = |key: &str| {
        list(&d, key)
            .iter()
            .map(|c| n(&c["disk_bytes"]))
            .sum::<u64>()
    };
    assert_eq!(sum("categories") + n(&d["overhead_bytes"]), total);
    let first: Vec<&Value> = list(&d, "tree")
        .iter()
        .filter(|r| r["depth"] == 1)
        .collect();
    assert_eq!(first.len(), 4);
    let shown: u64 = first.iter().map(|r| n(&r["disk_bytes"])).sum();
    assert_eq!(
        shown + n(&d["smaller"]["disk_bytes"]) + n(&d["own_bytes"]),
        total
    );
    assert_eq!(d["smaller"]["folders"], 8);
    assert_eq!(list(&d, "largest_files").len(), 4);
    assert_eq!(list(&d, "largest_folders").len(), 4);
}

#[test]
fn limits_of_depth_and_top() {
    let env = Env::new();
    file(&env, "a/b/f.bin", 5000);
    for good in [
        ["--depth", "0"],
        ["--depth", "100"],
        ["--top", "1"],
        ["--top", "1000"],
    ] {
        let d = usage(&env, &good);
        assert_eq!(d[&good[0][2..]].to_string(), good[1]);
    }
    for bad in [
        "--depth=101",
        "--depth=-1",
        "--depth=two",
        "--depth=",
        "--depth=99999999999999999999999",
        "--top=0",
        "--top=1001",
        "--top=-5",
        "--top=1.5",
    ] {
        let (code, v) = json(env.cmd().arg("usage").arg(&env.src).args(["--json", bad]));
        assert_eq!(code, 2, "{bad}: {v}");
        assert_eq!(v["ok"], false);
        assert_eq!(v["command"], "usage", "{bad}");
        assert_eq!(v["error"]["code"], "usage_error", "{bad}");
    }
}

#[test]
fn relative_source_and_trailing_separator() {
    let env = Env::new();
    file(&env, "a/f.bin", 5000);
    let want = usage(&env, &[]);
    for dir in [".", "./", "a/.."] {
        let (code, v) = json(
            env.cmd()
                .current_dir(&env.src)
                .args(["usage", dir, "--json"]),
        );
        assert_eq!(code, 0, "{v}");
        assert_eq!(v["data"], want, "{dir}");
    }
}

#[test]
fn output_does_not_grow_with_the_number_of_files() {
    let env = Env::new();
    for i in 0..5000 {
        fs::write(
            env.src.join(format!("a rather long file name {i:05}.txt")),
            b"x",
        )
        .unwrap();
    }
    assert!(usage(&env, &[]).to_string().len() < 4096);
    assert!(human(&env, &[]).lines().count() < 40);
}

#[test]
fn json_nesting_does_not_grow_with_depth() {
    fn nesting(v: &Value) -> usize {
        match v {
            Value::Array(a) => 1 + a.iter().map(nesting).max().unwrap_or(0),
            Value::Object(o) => 1 + o.values().map(nesting).max().unwrap_or(0),
            _ => 0,
        }
    }
    let env = Env::new();
    file(&env, &format!("{}f.bin", "d/".repeat(60)), 50_000);
    let d = usage(&env, &["--depth", "100"]);
    assert_eq!(list(&d, "tree").len(), 60);
    assert!(nesting(&d) <= 4);
    let out = human(&env, &["--depth", "100"]);
    assert_eq!(out.lines().filter(|l| l.ends_with(" d/")).count(), 60);
}

#[test]
fn zero_total_has_no_broken_numbers() {
    let env = Env::new();
    for i in 0..5 {
        env.file(&format!("e{i}/s/empty.txt"), b"");
    }
    let out = human(&env, &["--depth", "5"]);
    assert!(!out.contains("NaN") && !out.contains("inf"), "{out}");
    assert!(!out.contains("largest files"), "{out}");
    let d = usage(&env, &["--depth", "5"]);
    assert_eq!(d["totals"]["files"], 5);
    assert_eq!(d["totals"]["apparent_bytes"], 0);
    assert!(list(&d, "largest_files").is_empty());
}

#[cfg(unix)]
mod unix {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    const ODD: [&str; 6] = [
        "line\nbreak",
        "esc\u{1b}[2Jape",
        "back\\slash",
        "quote\"'`",
        "tab\tand\rreturn",
        "日本語 🎉",
    ];

    #[test]
    fn odd_names_are_exact_in_json() {
        let env = Env::new();
        for (i, name) in ODD.iter().enumerate() {
            file(&env, &format!("{name}/{name}.bin"), 20_000 * (6 - i));
        }
        let d = usage(&env, &[]);
        let paths = |key: &str| -> Vec<String> {
            list(&d, key)
                .iter()
                .map(|v| v["path"].as_str().unwrap().to_owned())
                .collect()
        };
        assert_eq!(paths("tree"), ODD);
        assert_eq!(paths("largest_folders"), ODD);
        assert_eq!(paths("largest_files"), ODD.map(|n| format!("{n}/{n}.bin")));
    }

    #[test]
    fn odd_names_do_not_change_the_lines_for_people() {
        let (odd, plain) = (Env::new(), Env::new());
        for (i, name) in ODD.iter().enumerate() {
            let len = 20_000 * (6 - i);
            file(&odd, &format!("{name}/{name}.bin"), len);
            file(&plain, &format!("n{i}/n{i}.bin"), len);
        }
        let (a, b) = (human(&odd, &[]), human(&plain, &[]));
        assert_eq!(a.lines().count(), b.lines().count(), "{a}");
        assert!(!a.chars().any(|c| c.is_control() && c != '\n'), "{a:?}");
        // Numbers come first: they line up whatever the name is.
        for (x, y) in a.lines().zip(b.lines()).skip(1) {
            let head = |l: &str| l.chars().take(10).collect::<String>();
            assert_eq!(head(x), head(y));
        }
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn non_utf8_names_in_both_outputs() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let env = Env::new();
        let dir = env.src.join(OsStr::from_bytes(b"caf\xe9"));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("ok.bin");
        fs::write(&path, vec![b'x'; 30_000]).unwrap();
        fs::File::open(&path).unwrap().sync_all().unwrap();
        let d = usage(&env, &[]);
        assert_eq!(d["tree"][0]["path"]["unix_bytes"], "636166e9");
        assert_eq!(
            d["largest_files"][0]["path"]["unix_bytes"],
            "636166e92f6f6b2e62696e"
        );
        assert!(human(&env, &[]).contains("caf\u{fffd}/"));
    }

    #[test]
    fn unreadable_source_is_an_io_error() {
        let env = Env::new();
        file(&env, "a.bin", 10);
        fs::set_permissions(&env.src, fs::Permissions::from_mode(0o000)).unwrap();
        let is_root = fs::read_dir(&env.src).is_ok();
        let (code, v) = json(env.cmd().arg("usage").arg(&env.src).arg("--json"));
        fs::set_permissions(&env.src, fs::Permissions::from_mode(0o755)).unwrap();
        if is_root {
            return;
        }
        assert_eq!((code, &v["error"]["code"]), (1, &"io_error".into()));
        assert_eq!(v["command"], "usage");
    }

    #[test]
    fn many_unreadable_folders_list_ten() {
        let env = Env::new();
        let dirs: Vec<_> = (0..14)
            .map(|i| env.src.join(format!("locked{i:02}")))
            .collect();
        for dir in &dirs {
            fs::create_dir(dir).unwrap();
            fs::set_permissions(dir, fs::Permissions::from_mode(0o000)).unwrap();
        }
        let is_root = fs::read_dir(&dirs[0]).is_ok();
        let d = usage(&env, &[]);
        let out = human(&env, &[]);
        for dir in &dirs {
            fs::set_permissions(dir, fs::Permissions::from_mode(0o755)).unwrap();
        }
        if is_root {
            return;
        }
        let unreadable = &d["not_counted"]["unreadable"];
        assert_eq!(unreadable["count"], 14);
        assert_eq!(list(unreadable, "paths").len(), 10);
        assert_eq!(d["totals"]["folders"], 14, "unreadable ones included");
        assert!(out.lines().next().unwrap().contains("at least"), "{out}");
        assert!(out.contains("4 more"), "{out}");
    }

    #[test]
    fn sparse_only_folder_and_linked_source() {
        let env = Env::new();
        let sparse = fs::File::create(env.src.join("disk.img")).unwrap();
        sparse.set_len(1 << 30).unwrap();
        sparse.sync_all().unwrap();
        let link = env.base.join("link");
        symlink(&env.src, &link).unwrap();
        let (code, v) = json(env.cmd().arg("usage").arg(&link).arg("--json"));
        assert_eq!(code, 0, "{v}");
        assert_eq!(v["data"]["source"], env.src.to_str().unwrap());
        assert_eq!(v["data"]["totals"]["apparent_bytes"], 1u64 << 30);
        let out = human(&env, &[]);
        assert!(!out.contains("NaN"), "{out}");
        if v["data"]["totals"]["disk_bytes"] == 0 {
            assert!(out.contains("1.0 GiB long"), "{out}");
        }
    }
}
