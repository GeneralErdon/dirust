#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Auditor (M2 Task 12): hostile template values and hostile template text.
//!
//! - `--set` values that try to escape `dest` or produce bad segments.
//! - Parser hostility: 10 MB TOML, 10 000-deep nesting, 10 000 placeholders,
//!   pathological globs and exclude globs, all within a 5 s bound.
//! - Shape matching on hostile patterns (bounded time).

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime};

use common::old_file;
use dirust_core::classify::Category;
use dirust_core::execute::{ApplyContext, apply};
use dirust_core::fsops::{FileSystem, RealFs};
use dirust_core::journal::OperationStatus;
use dirust_core::names::FolderLanguage;
use dirust_core::organize::date::DateSource;
use dirust_core::organize::scan::ScannedFile;
use dirust_core::organize::{OrganizeError, OrganizeRequest, organize_plan_with};
use dirust_core::paths::{AppDirs, ProtectedPaths};
use dirust_core::plan::{Action, Plan};
use dirust_core::progress::{CancelToken, NoProgress};
use dirust_core::session::Session;
use dirust_core::template::pattern::{PathPattern, RenderCtx};
use dirust_core::template::store::TemplateStore;
use dirust_core::template::{Template, TemplateError, parse_size, parse_template, resolve_vars};
use jiff::civil::{Date, date};

// ---------------------------------------------------------------- helpers

/// Run `f` on a thread with a main-thread-sized stack; fail if it takes
/// longer than `secs` or panics.
fn within<T: Send + 'static>(secs: u64, what: &str, f: impl FnOnce() -> T + Send + 'static) -> T {
    try_within(secs, what, f).unwrap_or_else(|e| panic!("{e}"))
}

/// Like [`within`], returning the failure instead of panicking.
fn try_within<T: Send + 'static>(
    secs: u64,
    what: &str,
    f: impl FnOnce() -> T + Send + 'static,
) -> Result<T, String> {
    let (tx, rx) = mpsc::channel();
    let started = Instant::now();
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(move || {
            let _ = tx.send(f());
        })
        .unwrap();
    match rx.recv_timeout(Duration::from_secs(secs)) {
        Ok(v) => Ok(v),
        Err(mpsc::RecvTimeoutError::Timeout) => {
            Err(format!("{what}: still running after {secs} s (hang)"))
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            Err(format!("{what}: panicked after {:?}", started.elapsed()))
        }
    }
}

fn fixed_date(_file: &ScannedFile, _c: Category) -> Option<(Date, DateSource)> {
    Some((date(2024, 3, 9), DateSource::Modified))
}

struct W {
    _dir: tempfile::TempDir,
    base: PathBuf,
    src: PathBuf,
    protected: ProtectedPaths,
}

impl W {
    fn new() -> W {
        let dir = tempfile::tempdir().unwrap();
        let base = RealFs.canonicalize(dir.path()).unwrap();
        let src = base.join("src");
        fs::create_dir(&src).unwrap();
        fs::create_dir(base.join("data")).unwrap();
        let protected = ProtectedPaths::new(
            &base.join("home"),
            &AppDirs {
                config_dir: base.join("cfg"),
                data_dir: base.join("data"),
            },
        );
        W {
            _dir: dir,
            base,
            src,
            protected,
        }
    }

    fn req(
        &self,
        template: Template,
        vars: BTreeMap<String, String>,
        recursive: bool,
    ) -> OrganizeRequest {
        OrganizeRequest {
            source: self.src.clone(),
            dest: self.src.clone(),
            template,
            template_label: "t".to_owned(),
            vars,
            recursive,
            include_hidden: false,
            exclude: vec![],
            min_age: Duration::from_secs(60),
            lang: FolderLanguage::En,
            protected: self.protected.clone(),
            assignments: None,
            assignment_issues: Vec::new(),
            pins: Default::default(),
            include_hand_placed: false,
        }
    }

    fn plan(&self, req: &OrganizeRequest) -> Plan {
        organize_plan_with(req, &RealFs, SystemTime::now(), &fixed_date)
            .unwrap()
            .0
    }

    fn apply(&self, plan: &Plan) -> OperationStatus {
        let mut session = Session::open_at(
            &self.base.join("data/apply.lock"),
            &self.base.join("data/journal.db"),
            &RealFs,
        )
        .unwrap();
        apply(
            plan,
            ApplyContext {
                fs: &RealFs,
                session: &mut session,
                protected: &self.protected,
                progress: &NoProgress,
                cancel: &CancelToken::default(),
            },
        )
        .unwrap_or_else(|e| panic!("apply rejected the plan: {e}\n{plan:#?}"))
        .status
    }
}

fn template_with_path(path: &str) -> Template {
    let text = format!(
        "name = \"t\"\n[vars.event]\nprompt = \"e\"\n[[rules]]\npath = {}\n",
        toml_string(path)
    );
    parse_template(&text)
        .unwrap_or_else(|e| panic!("{path}: {e:?}"))
        .0
}

fn toml_string(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if c.is_control() => out.push_str(&format!("\\u{:04X}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

const RESERVED: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Spec §6.5 / anti-goals: a rendered folder segment is never empty, `.`,
/// `..`, longer than 255 bytes, a reserved name, and never holds a
/// separator, NUL, control or `<>:"|?*` character or ends in a dot/space.
fn assert_safe_segment(seg: &str, value: &str) {
    assert!(!seg.is_empty(), "empty segment for {value:?}");
    assert!(
        seg != "." && seg != "..",
        "dot segment {seg:?} for {value:?}"
    );
    assert!(
        seg.len() <= 255,
        "segment of {} bytes for {value:?}",
        seg.len()
    );
    assert!(
        !seg.chars()
            .any(|c| c.is_control() || "/\\<>:\"|?*\0".contains(c)),
        "forbidden char in {seg:?} for {value:?}"
    );
    assert!(
        !seg.ends_with('.') && !seg.ends_with(' '),
        "trailing dot/space in {seg:?} for {value:?}"
    );
    let base = seg.split('.').next().unwrap_or(seg);
    assert!(
        !RESERVED.iter().any(|r| r.eq_ignore_ascii_case(base)),
        "reserved name {seg:?} for {value:?}"
    );
    assert!(
        unicode_normalization::is_nfc(seg),
        "segment {seg:?} is not NFC for {value:?}"
    );
}

fn hostile_values() -> Vec<String> {
    vec![
        "../../etc".to_owned(),
        "..".to_owned(),
        ".".to_owned(),
        "...".to_owned(),
        "/abs".to_owned(),
        "/".to_owned(),
        "C:\\x".to_owned(),
        "C:".to_owned(),
        "\\\\srv\\s".to_owned(),
        "..\\..\\x".to_owned(),
        "dir/../..".to_owned(),
        "CON".to_owned(),
        "con.txt".to_owned(),
        "nul ".to_owned(),
        "COM1.tar.gz".to_owned(),
        "Lpt9.".to_owned(),
        "a/b".to_owned(),
        String::new(),
        " . ".to_owned(),
        "  ".to_owned(),
        ". .".to_owned(),
        "x".repeat(10 * 1024),
        "\u{e9}".repeat(5000),
        format!("{}..", "y".repeat(253)),
        "\u{202E}cod.exe".to_owned(),
        "\u{202E}..".to_owned(),
        "a\0b".to_owned(),
        "\n".to_owned(),
        "tab\there".to_owned(),
        "*?<>|\":".to_owned(),
        "%2e%2e".to_owned(),
        "e\u{301}".to_owned(),
    ]
}

// ------------------------------------------------- hostile --set values

#[test]
fn hostile_set_values_never_escape_dest_and_give_safe_segments() {
    let patterns = [
        "{event}",
        "{event}/{year}",
        "pre{event}post",
        "{event}{year}",
        "{year}/{event}/{event}",
        "{event}.{month:02}",
    ];
    for pattern in patterns {
        for value in hostile_values() {
            let w = W::new();
            old_file(&w.src.join("a.jpg"), b"jpeg");
            old_file(&w.src.join("b.txt"), b"text");
            let template = template_with_path(pattern);
            let mut set = BTreeMap::new();
            set.insert("event".to_owned(), value.clone());
            let vars = resolve_vars(&template, &set).unwrap();
            let req = w.req(template, vars, false);
            let plan = w.plan(&req);
            let moves = plan
                .actions
                .iter()
                .filter(|a| matches!(a, Action::Move { .. }))
                .count();
            assert_eq!(moves, 2, "{pattern} / {value:?}: {plan:#?}");
            for action in &plan.actions {
                let path = match action {
                    Action::Move { to, .. } => to.parent().unwrap(),
                    Action::CreateDir { path } => path.as_path(),
                    _ => continue,
                };
                assert!(path.starts_with(&w.src), "{} escapes", path.display());
                for c in path.strip_prefix(&w.src).unwrap().components() {
                    let Component::Normal(seg) = c else {
                        panic!(
                            "{pattern} / {value:?}: component {c:?} in {}",
                            path.display()
                        );
                    };
                    assert_safe_segment(seg.to_str().unwrap(), &value);
                }
            }
            assert_eq!(
                w.apply(&plan),
                OperationStatus::Completed,
                "{pattern} / {value:?}"
            );
            // Everything stayed inside the tree.
            assert!(!w.base.join("etc").exists() && !Path::new("/abs").exists());
            let again = w.plan(&req);
            assert!(
                again.actions.is_empty(),
                "{pattern} / {value:?}: not idempotent: {:#?}",
                again.actions
            );
        }
    }
}

#[test]
fn hostile_event_with_builtin_photos_trip() {
    let store = TemplateStore::new(PathBuf::from("/nonexistent-user-templates"));
    for value in hostile_values() {
        let w = W::new();
        old_file(&w.src.join("a.jpg"), b"jpeg");
        old_file(&w.src.join("v.mp4"), b"mp4!");
        let template = store.load("photos-trip").unwrap();
        let mut set = BTreeMap::new();
        set.insert("event".to_owned(), value.clone());
        let vars = resolve_vars(&template, &set).unwrap();
        let req = w.req(template, vars, false);
        let plan = w.plan(&req);
        for action in &plan.actions {
            if let Action::Move { to, .. } = action {
                let rel = to.strip_prefix(&w.src).unwrap();
                let segs: Vec<_> = rel.components().collect();
                assert_eq!(segs.len(), 4, "{value:?}: {}", rel.display());
                assert!(matches!(segs[1], Component::Normal(_)), "{value:?}");
                assert_safe_segment(segs[1].as_os_str().to_str().unwrap(), &value);
            }
        }
        assert_eq!(w.apply(&plan), OperationStatus::Completed, "{value:?}");
    }
}

/// `" . "` → `_`; `..` → `__`; NFD values are stored NFC (spec §6.5).
#[test]
fn sanitized_segments_have_the_documented_spelling() {
    let cases = [
        (" . ", "_"),
        ("..", "__"),
        ("", "_"),
        ("CON", "CON_"),
        ("con.x", "con_.x"),
        ("a/b", "a_b"),
        ("e\u{301}", "\u{e9}"),
    ];
    for (value, expected) in cases {
        let w = W::new();
        old_file(&w.src.join("a.jpg"), b"jpeg");
        let template = template_with_path("{event}");
        let mut set = BTreeMap::new();
        set.insert("event".to_owned(), value.to_owned());
        let vars = resolve_vars(&template, &set).unwrap();
        let plan = w.plan(&w.req(template, vars, false));
        let Some(Action::Move { to, .. }) = plan
            .actions
            .iter()
            .find(|a| matches!(a, Action::Move { .. }))
        else {
            panic!("{value:?}: no move");
        };
        let folder = to.parent().unwrap().file_name().unwrap();
        assert_eq!(folder.to_str().unwrap(), expected, "value {value:?}");
    }
}

// ------------------------------------------------- parser hostility

#[test]
fn ten_megabyte_template_text_is_handled_quickly() {
    let comment = format!("# {}\n", "x".repeat(1000));
    let text = format!(
        "name = \"big\"\n{}[[rules]]\npath = \"x\"\n",
        comment.repeat(10 * 1024)
    );
    assert!(text.len() > 10_000_000);
    within(5, "parse_template(10 MB of comments)", move || {
        let _ = parse_template(&text);
    });

    let long = format!(
        "name = \"{}\"\n[[rules]]\npath = \"x\"\n",
        "n".repeat(10 * 1024 * 1024)
    );
    within(5, "parse_template(10 MB string)", move || {
        let _ = parse_template(&long);
    });

    let many_rules = "[[rules]]\npath = \"{category}/{year}\"\n".repeat(300_000);
    let text = format!("name = \"r\"\n{many_rules}");
    assert!(text.len() > 10_000_000);
    // Linear, but 300k rules in a debug build on a slow CI runner can pass
    // 5 s; the bound is there to catch hangs. (Real template files are capped
    // at 1 MiB before parsing.)
    let bound = if cfg!(debug_assertions) { 20 } else { 5 };
    within(bound, "parse_template(300k rules)", move || {
        let _ = parse_template(&text);
    });
}

#[test]
fn ten_megabyte_template_file_is_refused_by_the_store() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("big.toml");
    let comment = format!("# {}\n", "x".repeat(1000));
    fs::write(
        &path,
        format!(
            "name = \"big\"\n{}[[rules]]\npath = \"x\"\n",
            comment.repeat(10 * 1024)
        ),
    )
    .unwrap();
    let store = TemplateStore::new(dir.path().join("user"));
    let spec = path.to_string_lossy().into_owned();
    let result = within(5, "load 10 MB template file", move || {
        store.load(&spec).map(|_| ())
    });
    match result {
        Err(TemplateError::Invalid(issues)) => assert_eq!(issues[0].code, "syntax"),
        other => panic!("expected template_invalid/syntax, got {other:?}"),
    }
}

#[test]
fn nesting_ten_thousand_levels_deep_is_a_clean_syntax_issue() {
    let n = 10_000;
    let texts = [
        format!("name = \"x\"\na = {}{}\n", "[".repeat(n), "]".repeat(n)),
        format!("name = \"x\"\na = {}1{}\n", "{b=".repeat(n), "}".repeat(n)),
        format!("name = \"x\"\n[{}]\n", vec!["a"; n].join(".")),
        format!("name = \"x\"\n{} = 1\n", vec!["a"; n].join(".")),
        format!(
            "name = \"x\"\n[[rules]]\npath = \"x\"\nmatch = {}1{}\n",
            "{a=".repeat(n),
            "}".repeat(n)
        ),
        format!("name = \"x\"\na = {}\n", "[{a=".repeat(n / 2)),
    ];
    for (i, text) in texts.into_iter().enumerate() {
        let result = within(5, &format!("deep nesting #{i}"), move || {
            parse_template(&text).map(|_| ())
        });
        let issues = result.expect_err("deeply nested TOML must not be a valid template");
        assert!(!issues.is_empty(), "case {i}");
    }
}

#[test]
fn a_pattern_with_ten_thousand_placeholders_is_bounded() {
    let paths = [
        "{year}".repeat(10_000),
        "{event}".repeat(10_000),
        "{month:02}-".repeat(10_000),
        format!("{}x", "{".repeat(10_000)),
        "}".repeat(10_000),
        "{{".repeat(100_000),
        "{year}/".repeat(10_000) + "x",
        "{category.nope}".repeat(10_000),
        "{a:".repeat(10_000),
    ];
    for (i, path) in paths.into_iter().enumerate() {
        let text = format!(
            "name = \"t\"\n[vars.event]\nprompt = \"e\"\n[[rules]]\npath = {}\n",
            toml_string(&path)
        );
        let parsed = within(5, &format!("parse pattern #{i}"), move || {
            parse_template(&text).map(|(t, _)| t)
        });
        // If it parses, rendering and planning must also stay bounded.
        if let Ok(template) = parsed {
            let w = W::new();
            old_file(&w.src.join("a.jpg"), b"jpeg");
            let mut set = BTreeMap::new();
            if template.vars.iter().any(|v| v.name == "event") {
                set.insert("event".to_owned(), "e".to_owned());
            }
            let vars = resolve_vars(&template, &set).unwrap();
            let req = w.req(template, vars, false);
            let _w = within(5, &format!("plan with pattern #{i}"), move || {
                let plan = organize_plan_with(&req, &RealFs, SystemTime::now(), &fixed_date);
                drop(plan);
                w
            });
        }
    }
}

/// Shape matching with many adjacent numeric placeholders must not
/// backtrack exponentially (spec §7.4 match + parent §12: "if a regex is
/// used ... tested against pathological input"; the hand-written matcher
/// gets the same treatment).
#[test]
fn shape_matching_adjacent_numbers_is_bounded() {
    let pattern = PathPattern::parse(&"{month}".repeat(40)).unwrap();
    let folder = vec![format!("{}x", "1".repeat(60))];
    let vars = BTreeMap::new();
    within(5, "matches_shape({month}x40 vs 111…1x)", move || {
        let ctx = RenderCtx {
            date: None,
            category: Category::Image,
            lang: FolderLanguage::En,
            ext: Some("jpg"),
            stem: Some("a"),
            vars: &vars,
            captures: &[],
        };
        pattern.matches_shape(&folder, &ctx)
    });
}

/// The same hang, reached through `organize -R` with a hostile user
/// template and a folder under dest.
#[test]
fn organize_recursive_with_adjacent_numbers_template_is_bounded() {
    let w = W::new();
    old_file(
        &w.src.join(format!("{}x", "1".repeat(60))).join("a.jpg"),
        b"jpeg",
    );
    let template = template_with_path(&"{day}".repeat(40));
    let req = w.req(template, BTreeMap::new(), true);
    let _w = within(5, "organize -R with {day}x40", move || {
        let r = organize_plan_with(&req, &RealFs, SystemTime::now(), &fixed_date).map(|_| ());
        assert!(r.is_ok());
        w
    });
}

fn pathological_globs() -> Vec<String> {
    let mut nested = String::new();
    for i in 0..1000 {
        nested.push_str(&format!("{{a{i},"));
    }
    nested.push('z');
    nested.push_str(&"}".repeat(1000));
    vec![
        nested,
        "**/".repeat(10_000) + "x",
        "*".repeat(100_000),
        "*a".repeat(5_000) + "b",
        "?".repeat(100_000),
        "[".repeat(10_000),
        "[a-z]".repeat(20_000),
        "{a,b}".repeat(5_000),
        format!("{{{}}}", vec!["x"; 50_000].join(",")),
        "\\".repeat(10_001),
        "[!]".to_owned(),
        "{".to_owned(),
        "}".to_owned(),
        String::new(),
    ]
}

#[test]
fn pathological_globs_in_templates_are_bounded() {
    let mut failures = Vec::new();
    for (i, glob) in pathological_globs().into_iter().enumerate() {
        let shown: String = glob.chars().take(24).collect();
        let text = format!(
            "name = \"g\"\n[[rules]]\nmatch = {{ glob = {} }}\npath = \"x\"\n",
            toml_string(&glob)
        );
        let parsed = match try_within(5, &format!("compile glob #{i} `{shown}…`"), move || {
            parse_template(&text).map(|(t, _)| t)
        }) {
            Ok(parsed) => parsed,
            Err(e) => {
                failures.push(e);
                continue;
            }
        };
        match parsed {
            Err(issues) => {
                if !issues
                    .iter()
                    .all(|i| i.code == "invalid_glob" || i.code == "syntax")
                {
                    failures.push(format!("glob #{i}: unexpected issues {issues:?}"));
                }
            }
            Ok(template) => {
                let w = W::new();
                old_file(&w.src.join("a".repeat(250) + ".jpg"), b"jpeg");
                old_file(&w.src.join("b".repeat(200)), b"other");
                let req = w.req(template, BTreeMap::new(), false);
                if let Err(e) = try_within(5, &format!("match glob #{i} `{shown}…`"), move || {
                    let _ = organize_plan_with(&req, &RealFs, SystemTime::now(), &fixed_date);
                    w
                }) {
                    failures.push(e);
                }
            }
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn pathological_exclude_globs_are_bounded() {
    for (i, glob) in pathological_globs().into_iter().enumerate() {
        let w = W::new();
        old_file(&w.src.join("a".repeat(250) + ".jpg"), b"jpeg");
        let mut req = w.req(template_with_path("x"), BTreeMap::new(), true);
        req.vars.insert("event".to_owned(), String::new());
        req.exclude = vec![glob];
        let result = within(5, &format!("exclude glob #{i}"), move || {
            organize_plan_with(&req, &RealFs, SystemTime::now(), &fixed_date)
                .map(|_| ())
                .map_err(|e| matches!(e, OrganizeError::InvalidExclude { .. }))
        });
        if let Err(is_invalid_exclude) = result {
            assert!(is_invalid_exclude, "exclude glob #{i}: wrong error kind");
        }
        drop(w);
    }
}

/// Spec §6.8 / §15: each malformed pattern gets its documented code.
#[test]
fn malformed_patterns_get_documented_codes() {
    let cases = [
        ("{year", "syntax"),
        ("year}", "syntax"),
        ("{}", "syntax"),
        ("{{year}", "syntax"),
        ("{month:3}", "bad_format_spec"),
        ("{month:02x}", "bad_format_spec"),
        ("{month:00}", "bad_format_spec"),
        ("{category:02}", "bad_format_spec"),
        ("{category.nope}", "unknown_category"),
        ("{Year}", "unknown_placeholder"),
        ("{ year }", "unknown_placeholder"),
        ("{nope}", "undeclared_variable"),
        ("a\\b", "backslash_in_path"),
        ("/abs", "path_escapes_dest"),
        ("\\\\srv\\share", "path_escapes_dest"),
        ("C:/x", "path_escapes_dest"),
        ("c:x", "path_escapes_dest"),
        ("a/../b", "path_escapes_dest"),
        ("./a", "path_escapes_dest"),
        ("a//b", "empty_path"),
        ("a/", "empty_path"),
        ("", "empty_path"),
    ];
    for (path, code) in cases {
        let text = format!("name = \"t\"\n[[rules]]\npath = {}\n", toml_string(path));
        let issues = parse_template(&text)
            .err()
            .unwrap_or_else(|| panic!("`{path}` must be invalid"));
        assert!(
            issues.iter().any(|i| i.code == code),
            "`{path}`: expected {code}, got {:?}",
            issues.iter().map(|i| i.code).collect::<Vec<_>>()
        );
    }
    // Literal braces are fine.
    let text = "name = \"t\"\n[[rules]]\npath = \"{{year}}\"\n";
    assert!(parse_template(text).is_ok());
}

/// A path that is a lone `..` after sanitization could only come from
/// literal text, which the parser refuses; a literal `...` folder is fine
/// but must not render as `..` or `.`.
#[test]
fn literal_dot_runs_render_safely() {
    for path in ["...", ". .", "a/ ..", ".. ", "x/....", "{year}/. ."] {
        let text = format!("name = \"t\"\n[[rules]]\npath = {}\n", toml_string(path));
        let Ok((template, _)) = parse_template(&text) else {
            continue;
        };
        let w = W::new();
        old_file(&w.src.join("a.jpg"), b"jpeg");
        let plan = w.plan(&w.req(template, BTreeMap::new(), false));
        for action in &plan.actions {
            if let Action::Move { to, .. } = action {
                for c in to
                    .strip_prefix(&w.src)
                    .unwrap()
                    .parent()
                    .unwrap()
                    .components()
                {
                    let Component::Normal(seg) = c else {
                        panic!("`{path}` rendered component {c:?}");
                    };
                    assert_safe_segment(seg.to_str().unwrap(), path);
                }
            }
        }
    }
}

#[test]
fn hostile_sizes_never_panic() {
    let inputs = [
        "99999999999999999999",
        "18446744073709551615",
        "18446744073709551616",
        "18446744073709551615 TiB",
        "17179869184TiB",
        "1.99999999999999999999999GiB",
        "0.0000000001",
        "-1",
        "1e9",
        "1..5MB",
        ".5MB",
        "5.MB",
        "  ",
        "",
        "MB",
        "1 2 MB",
        "１MB",
        "1.5 \u{0}MB",
    ];
    for input in inputs {
        let _ = within(1, input, move || parse_size(input));
    }
    assert_eq!(parse_size("18446744073709551615"), Some(u64::MAX));
    assert_eq!(parse_size("17179869184TiB"), None, "overflow must be None");
    let text =
        "name = \"t\"\n[[rules]]\nmatch = { min_size = -5, max_size = 1e300 }\npath = \"x\"\n";
    let issues = parse_template(text).expect_err("negative/float sizes are invalid");
    assert!(
        issues.iter().all(|i| i.code == "invalid_size"),
        "{issues:?}"
    );
}

#[test]
fn hostile_config_text_is_bounded() {
    let dir = tempfile::tempdir().unwrap();
    let n = 10_000;
    let texts = [
        format!("exclude = {}{}\n", "[".repeat(n), "]".repeat(n)),
        format!("{} = 1\n", vec!["a"; n].join(".")),
        format!("# {}\n", "x".repeat(10 * 1024 * 1024)),
        "auto_approve = \"true\"\n".to_owned(),
        format!("exclude = [{}]\n", vec!["\"{a,b}\""; 100_000].join(",")),
        "\u{feff}auto_approve = true\n".to_owned(),
    ];
    for (i, text) in texts.into_iter().enumerate() {
        let path = dir.path().join(format!("c{i}.toml"));
        fs::write(&path, &text).unwrap();
        let result = within(5, &format!("config #{i}"), move || {
            dirust_core::config::load(&path).map(|c| c.auto_approve)
        });
        if i == 3 {
            assert!(
                result.is_err(),
                "a string \"true\" must not enable auto_approve"
            );
        }
    }
}
