#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Adversarial CLI tests for M2b (spec §5, §7, §8, §9, §13).

mod common;

use std::fs;
use std::path::Path;

use common::{Env, json, old_file};
use serde_json::{Value, json as js};

const IMAGES_ONLY: &str = r#"
name = "images-only"
[[rules]]
match = { category = "image" }
path = "Images"
"#;

fn write(env: &Env, name: &str, bytes: impl AsRef<[u8]>) -> String {
    let path = env.base.join(name);
    fs::write(&path, bytes).unwrap();
    path.to_string_lossy().into_owned()
}

fn src(env: &Env) -> String {
    env.src.to_string_lossy().into_owned()
}

/// `organize src -t images-only --json` plus `extra`.
fn organize(env: &Env, extra: &[&str]) -> (i32, Value) {
    let t = write(env, "t.toml", IMAGES_ONLY);
    json(
        env.cmd()
            .args(["organize", &src(env), "-t", &t, "--json"])
            .args(extra),
    )
}

/// Assign `pairs`, applied with `--yes -R`; returns the JSON.
fn assign(env: &Env, pairs: &[(&str, &str)]) -> Value {
    let map: serde_json::Map<String, Value> = pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), js!(v)))
        .collect();
    let file = write(
        env,
        "assign.json",
        js!({ "version": 1, "assign": map }).to_string(),
    );
    let (code, v) = organize(env, &["-R", "--assign", &file, "--yes"]);
    assert_eq!(code, 0, "{v}");
    v
}

fn leftovers(v: &Value) -> Vec<String> {
    v["data"]["leftovers"]["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["path"].as_str().unwrap().to_owned())
        .collect()
}

// ------------------------------------------------------------- pins

/// §9.1: a pin "survives a crash exactly like the move record", §13.8. The
/// first run after the crash must already respect it.
#[test]
fn first_run_after_a_crash_moves_the_hand_placed_file() {
    let env = Env::new();
    env.file("a.jpg", b"jpeg");
    assign(&env, &[("a.jpg", "Memories/X")]);
    let placed = env.src.join("Memories/X/a.jpg");
    assert!(placed.is_file());
    // The state a crash between the move and `mark_done` leaves.
    {
        let conn = rusqlite::Connection::open(env.data_dir().join("journal.db")).unwrap();
        let n = conn
            .execute(
                "UPDATE actions SET status = 'pending', after_size = NULL, after_mtime_ns = NULL \
                 WHERE action_json LIKE '%\"pinned\":true%'",
                [],
            )
            .unwrap();
        assert_eq!(n, 1);
        conn.execute_batch("DELETE FROM pins; UPDATE operations SET status = 'running';")
            .unwrap();
    }
    env.file("b.jpg", b"new picture");
    let (code, v) = organize(&env, &["-R", "--yes"]);
    assert_eq!(code, 0, "{v}");
    assert!(
        placed.is_file(),
        "the hand-placed file was moved by a rule: {}",
        v["data"]["result"]
    );
}

/// §9.1, §9.2: undoing a second assignment takes the file back to the first
/// one, which was not undone, so a later run must still leave it there. The
/// folder keeps another file, so it exists while the picture is away.
#[test]
fn undoing_a_second_assignment_forgets_the_first() {
    let env = Env::new();
    env.file("a.jpg", b"jpeg");
    env.file("Memories/X/keep.txt", b"stays");
    assign(&env, &[("a.jpg", "Memories/X")]);
    assign(&env, &[("Memories/X/a.jpg", "Memories/Y")]);
    assert!(env.src.join("Memories/Y/a.jpg").is_file());
    let (code, v) = json(env.cmd().args(["undo", "--yes", "--json"]));
    assert_eq!(code, 0, "{v}");
    let first = env.src.join("Memories/X/a.jpg");
    assert!(first.is_file());
    let (code, v) = organize(&env, &["-R", "--yes"]);
    assert_eq!(code, 0, "{v}");
    assert!(first.is_file(), "moved by a rule: {v}");
}

/// §16.2: undo removes the pins of an operation that only pinned.
#[test]
fn undo_after_assigning_files_already_in_place_fails() {
    let env = Env::new();
    env.file("Work/n.txt", b"n");
    let v = assign(&env, &[("Work/n.txt", "Work")]);
    assert_eq!(v["data"]["assigned"]["already_placed"], 1, "{v}");
    let (code, v) = json(env.cmd().args(["undo", "--yes", "--json"]));
    assert_eq!(code, 0, "nothing was undone before: {v}");
    let (_, v) = organize(&env, &["-R", "--dry-run", "--leftovers"]);
    assert_eq!(leftovers(&v), ["Work/n.txt"]);
}

/// §8.2, §13.4: files change between preview and run. Nothing is moved on a
/// stale plan and no pin is written.
#[test]
fn deleted_or_edited_file_between_preview_and_apply() {
    let env = Env::new();
    env.file("a.txt", b"a");
    env.file("b.txt", b"b");
    let file = write(
        &env,
        "assign.json",
        r#"{"version":1,"assign":{"a.txt":"W","b.txt":"W"}}"#,
    );
    let (code, v) = organize(&env, &["--assign", &file, "--no-input"]);
    assert_eq!(code, 3, "{v}");
    let plan = v["error"]["details"]["plan_file"]
        .as_str()
        .unwrap()
        .to_owned();
    fs::remove_file(env.src.join("b.txt")).unwrap();
    let (code, v) = json(env.cmd().args(["apply", &plan, "--yes", "--json"]));
    assert_eq!(
        (code, v["error"]["code"].as_str()),
        (1, Some("stale_plan")),
        "{v}"
    );
    assert!(env.src.join("a.txt").is_file() && !env.src.join("W").exists());
    let (code, v) = organize(&env, &["--assign", &file, "--yes"]);
    assert_eq!(code, 2, "{v}");
    assert_eq!(v["error"]["details"]["issues"][0]["code"], "not_found");
    assert!(env.src.join("a.txt").is_file());
}

// ------------------------------------------------------- round trip

/// §7, §13.6: every path `--leftovers` prints is accepted as a key.
#[test]
fn a_printed_leftover_is_refused_as_a_key() {
    let env = Env::new();
    env.write_config("include_hidden = true\n");
    let mut names = vec![
        ".env copy",
        "#tag.txt",
        "{braces}.txt",
        "--yes",
        "-",
        "a  b.txt",
        "caf\u{e9}.txt",
        "\u{1f389} party.txt",
        "deep/.x/y z.txt",
        "it's.txt",
        "100%.txt",
    ];
    if cfg!(unix) {
        names.extend([
            "back\\slash.txt",
            "C:x.txt",
            "quo\"te.txt",
            "new\nline.txt",
            "sp ace .txt ",
        ]);
    }
    for n in &names {
        env.file(n, n.as_bytes());
    }
    let (code, v) = organize(&env, &["-R", "--dry-run", "--leftovers"]);
    assert_eq!(code, 0, "{v}");
    let listed = leftovers(&v);
    assert_eq!(listed.len(), names.len(), "{listed:?}");
    let pairs: Vec<(&str, &str)> = listed.iter().map(|p| (p.as_str(), "Placed")).collect();
    let v = assign(&env, &pairs);
    assert_eq!(v["data"]["assigned"]["planned"], names.len(), "{v}");
    let (_, v) = organize(&env, &["-R", "--dry-run", "--leftovers"]);
    assert_eq!(v["data"]["leftovers"]["total"], 0, "{v}");
    assert_eq!(v["data"]["totals"]["moves"], 0, "{v}");
}

// ------------------------------------------------------------- scan

/// §5: `--no-examples` leaves out every file name and word value, "for users
/// who do not want names sent to an AI". A dot inside a name without a real
/// extension must not turn the rest of the name into an `ext`.
#[test]
fn no_examples_leaks_name_text_as_an_extension() {
    let env = Env::new();
    env.file("Letter to Dr. Juana Perez", b"x");
    for args in [
        vec!["scan", "--no-examples", "--json"],
        vec!["scan", "--no-examples"],
    ] {
        let out = env.cmd().args(args).arg(&env.src).output().unwrap();
        let text = String::from_utf8(out.stdout).unwrap().to_lowercase();
        assert!(!text.contains("juana"), "{text}");
    }
}

/// §3, §5.1: the JSON is at most 16 KiB whatever the names are, the scanned
/// folder's own path included.
#[cfg(target_os = "linux")]
#[test]
fn hostile_source_path_breaks_the_byte_budget() {
    let env = Env::new();
    let mut dir = env.src.clone();
    for _ in 0..14 {
        dir.push("\u{1}".repeat(250));
    }
    fs::create_dir_all(&dir).unwrap();
    let (code, v) = json(env.cmd().args(["scan", "--json"]).arg(&dir));
    assert_eq!(code, 0);
    let size = v["data"].to_string().len();
    assert!(size <= 16 * 1024, "{size} bytes for an empty folder");
}

/// §5.1, §13.5: 64 wide subfolders with 255-byte names, `-R`, and names
/// whose JSON form is several times longer.
#[cfg(target_os = "linux")]
#[test]
fn wide_names_break_the_byte_budget() {
    let env = Env::new();
    for i in 0..64 {
        let dir = env.src.join(format!("{i:03}{}", "\u{2}".repeat(252)));
        old_file(
            &dir.join(format!("{}{}", "\"".repeat(200 - i), "\u{3}".repeat(i))),
            b"x",
        );
    }
    for extra in [None, Some("--no-examples")] {
        let (code, v) = json(
            env.cmd()
                .args(["scan", "-R", "--json"])
                .args(extra)
                .arg(&env.src),
        );
        assert_eq!(code, 0);
        let d = &v["data"];
        assert!(d.to_string().len() <= 16 * 1024);
        let sum: u64 = d["name_shapes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["files"].as_u64().unwrap())
            .sum();
        assert_eq!(
            sum + d["shapes_truncated"]["files"].as_u64().unwrap(),
            64,
            "{d}"
        );
    }
}

// ------------------------------------------------------ JSON errors

/// §8.5 and the M2 `--json` contract: every bad `--assign` input gives one
/// JSON document with a stable code, and moves nothing.
#[test]
fn a_bad_assign_input_has_no_json_error() {
    let env = Env::new();
    env.file("a.txt", b"a");
    let utf16: Vec<u8> = [0xFF, 0xFE]
        .into_iter()
        .chain(r#"{"version":1,"assign":{}}"#.encode_utf16().flat_map(u16::to_le_bytes))
        .collect();
    let mut big = br#"{"version":1,"assign":{}}"#.to_vec();
    big.resize((1 << 20) + 1, b' ');
    let cases: Vec<(&str, Vec<u8>, &str)> = vec![
        ("empty", vec![], "syntax"),
        ("utf16", utf16, "syntax"),
        (
            "latin1",
            b"{\"version\":1,\"assign\":{\"\xe9\":\"x\"}}".to_vec(),
            "syntax",
        ),
        ("big", big, "syntax"),
        ("deep", "[".repeat(100_000).into_bytes(), "syntax"),
        (
            "trailing",
            br#"{"version":1,"assign":{}} x"#.to_vec(),
            "syntax",
        ),
        (
            "nested",
            br#"{"version":1,"assign":{"a.txt":{"to":"x"}}}"#.to_vec(),
            "syntax",
        ),
        (
            "twice",
            br#"{"version":1,"assign":{},"assign":{"a.txt":"x"}}"#.to_vec(),
            "syntax",
        ),
        (
            "dup",
            br#"{"version":1,"assign":{"a.txt":"x","a.txt":"y"}}"#.to_vec(),
            "duplicate_key",
        ),
        (
            "escaped-dup",
            br#"{"version":1,"assign":{"a.txt":"x","\u0061.txt":"y"}}"#.to_vec(),
            "duplicate_key",
        ),
        (
            "abs",
            js!({"version":1,"assign":{env.src.join("a.txt").to_string_lossy():"x"}})
                .to_string()
                .into_bytes(),
            "not_found",
        ),
        (
            "nul",
            br#"{"version":1,"assign":{"a\u0000.txt":"x"}}"#.to_vec(),
            "not_found",
        ),
        (
            "long",
            js!({"version":1,"assign":{"k".repeat(5000):"x"}})
                .to_string()
                .into_bytes(),
            "not_found",
        ),
    ];
    for (name, bytes, code) in cases {
        let file = write(&env, "assign.json", &bytes);
        let (exit, v) = organize(&env, &["--assign", &file, "--yes"]);
        assert_eq!(exit, 2, "{name}: {v}");
        assert_eq!(v["error"]["code"], "invalid_assignments", "{name}: {v}");
        assert_eq!(
            v["error"]["details"]["issues"][0]["code"], code,
            "{name}: {v}"
        );
        assert!(env.src.join("a.txt").is_file(), "{name}");
    }
}

/// §8.1: exactly 1 MiB is allowed, with a BOM too.
#[test]
fn an_assign_file_of_exactly_the_limit_is_refused() {
    let env = Env::new();
    env.file("a.txt", b"a");
    let mut text = b"\xEF\xBB\xBF{\"version\":1,\"assign\":{\"a.txt\":\"W\"}}".to_vec();
    text.resize(1 << 20, b' ');
    let file = write(&env, "assign.json", &text);
    let (code, v) = organize(&env, &["--assign", &file, "--dry-run"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["data"]["assigned"]["planned"], 1);
}

/// §8.5: a FIFO nobody writes to must not block.
#[cfg(unix)]
#[test]
fn a_fifo_assign_file_blocks() {
    let env = Env::new();
    env.file("a.txt", b"a");
    let fifo = env.base.join("fifo");
    let made = std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .unwrap();
    assert!(made.success());
    // `Env::cmd` has a 30 s timeout: a blocked read fails the test.
    let (code, v) = organize(&env, &["--assign", &fifo.to_string_lossy(), "--dry-run"]);
    assert_eq!(code, 2, "{v}");
    assert_eq!(v["error"]["code"], "invalid_assignments");
    assert_eq!(v["error"]["details"]["issues"][0]["code"], "syntax");
}

/// The `--json` contract for `scan`: one document on every error path.
#[test]
fn a_scan_error_has_no_json_document() {
    let env = Env::new();
    let file = env.file("a.txt", b"a");
    let missing = env.base.join("nope");
    let run =
        |dir: &Path, extra: &[&str]| json(env.cmd().args(["scan", "--json"]).arg(dir).args(extra));
    assert_eq!(run(&file, &[]).1["error"]["code"], "not_found");
    assert_eq!(run(&missing, &[]).1["error"]["code"], "not_found");
    let (code, v) = run(&env.src, &["--no-such-flag"]);
    assert_eq!(
        (code, v["error"]["code"].as_str()),
        (2, Some("usage_error"))
    );
    fs::create_dir_all(env.data_dir()).unwrap();
    fs::write(env.data_dir().join("journal.db"), b"not a database at all").unwrap();
    let (code, v) = run(&env.src, &[]);
    assert_eq!(
        (code, v["error"]["code"].as_str()),
        (1, Some("journal_unavailable")),
        "{v}"
    );
    env.write_config("nonsense = [");
    assert_eq!(run(&env.src, &[]).1["error"]["code"], "config_invalid");
}

/// §7: `--leftovers` with a fallback path lists nothing, unless the file has
/// no date (plan ruling 16); non-UTF-8 names are counted, never listed.
#[cfg(target_os = "linux")]
#[test]
fn non_utf8_leftovers_are_listed_or_lost() {
    use std::os::unix::ffi::OsStrExt;
    let env = Env::new();
    env.file("ok.txt", b"1");
    old_file(
        &env.src.join(std::ffi::OsStr::from_bytes(b"bad\xff.txt")),
        b"2",
    );
    old_file(
        &env.src
            .join(std::ffi::OsStr::from_bytes(b"dir\xff"))
            .join("inner.txt"),
        b"3",
    );
    let (code, v) = organize(&env, &["-R", "--dry-run", "--leftovers"]);
    assert_eq!(code, 0, "{v}");
    let l = &v["data"]["leftovers"];
    assert_eq!(
        (&l["total"], &l["unassignable"], &l["truncated"]),
        (&js!(3), &js!(2), &js!(0))
    );
    assert_eq!(leftovers(&v), ["ok.txt"]);
}
