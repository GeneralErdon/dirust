#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs;

use dirust_core::classify::Category;
use dirust_core::names::FolderLanguage;
use dirust_core::template::pattern::RenderCtx;
use dirust_core::template::store::{TemplateSource, TemplateStore};
use dirust_core::template::{
    Fallback, Severity, Template, TemplateError, VarError, parse_size, parse_template, resolve_vars,
};

const BUILTINS: [&str; 6] = [
    "by-type",
    "by-date",
    "photos",
    "photos-trip",
    "documents",
    "downloads",
];

fn empty_store() -> (tempfile::TempDir, TemplateStore) {
    let dir = tempfile::tempdir().unwrap();
    let store = TemplateStore::new(dir.path().join("templates"));
    (dir, store)
}

fn codes(issues: &[dirust_core::template::Issue]) -> BTreeSet<&'static str> {
    issues.iter().map(|i| i.code).collect()
}

#[test]
fn all_builtins_parse_without_issues() {
    let (_d, store) = empty_store();
    for name in BUILTINS {
        let (text, source) = store.resolve(name).unwrap();
        assert_eq!(source, TemplateSource::Builtin);
        let (template, warnings) = parse_template(&text).unwrap();
        assert!(warnings.is_empty(), "{name}: {warnings:?}");
        assert_eq!(template.name, name);
    }
}

#[test]
fn builtin_by_type_routes_every_category() {
    let (_d, store) = empty_store();
    let t = store.load("by-type").unwrap();
    let vars = BTreeMap::new();
    for category in Category::ALL {
        let rule = t
            .rules
            .iter()
            .find(|r| r.matcher.matches(OsStr::new("x"), category, 1))
            .expect("a rule");
        let ctx = RenderCtx {
            date: None,
            category,
            lang: FolderLanguage::En,
            ext: None,
            stem: None,
            vars: &vars,
        };
        assert_eq!(
            rule.path.render(&ctx).unwrap(),
            [FolderLanguage::En.category_name(category)]
        );
    }
}

#[test]
fn builtin_shapes_follow_spec() {
    let (_d, store) = empty_store();
    let trip = store.load("photos-trip").unwrap();
    assert!(trip.vars.iter().any(|v| v.name == "event" && v.required));
    assert!(matches!(trip.fallback, Fallback::Skip));
    let photos = store.load("photos").unwrap();
    assert!(matches!(photos.fallback, Fallback::Skip));
    assert!(
        !photos.rules[0]
            .matcher
            .matches(OsStr::new("a.pdf"), Category::Document, 1)
    );
}

#[test]
fn user_template_shadows_builtin() {
    let (_d, store) = empty_store();
    fs::create_dir_all(store.user_dir()).unwrap();
    fs::write(
        store.user_dir().join("by-type.toml"),
        "name = \"by-type\"\ndescription = \"mine\"\n[[rules]]\nmatch = {}\npath = \"{category}\"\n",
    )
    .unwrap();
    let list = store.list().unwrap();
    let entry = list.iter().find(|i| i.name == "by-type").unwrap();
    assert_eq!(entry.source, TemplateSource::User);
    assert!(entry.shadows_builtin);
    assert_eq!(list.iter().filter(|i| i.name == "by-type").count(), 1);
    assert_eq!(store.load("by-type").unwrap().description, "mine");
    let names: Vec<_> = list.iter().map(|i| i.name.as_str()).collect();
    let mut sorted = names.clone();
    sorted.sort_unstable();
    assert_eq!(names, sorted);
}

#[test]
fn invalid_user_template_still_listed() {
    let (_d, store) = empty_store();
    fs::create_dir_all(store.user_dir()).unwrap();
    fs::write(store.user_dir().join("broken.toml"), "name = ").unwrap();
    let list = store.list().unwrap();
    let entry = list.iter().find(|i| i.name == "broken").unwrap();
    assert!(
        entry.description.starts_with("(invalid:"),
        "{}",
        entry.description
    );
}

#[test]
fn file_path_spec_loads_directly() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.toml");
    fs::write(&path, "name = \"t\"\n[[rules]]\nmatch = {}\npath = \"x\"\n").unwrap();
    let store = TemplateStore::new(dir.path().join("templates"));
    let (_, source) = store.resolve(path.to_str().unwrap()).unwrap();
    assert_eq!(source, TemplateSource::File);
    assert_eq!(store.load(path.to_str().unwrap()).unwrap().name, "t");
}

#[test]
fn unknown_name_lists_available() {
    let (_d, store) = empty_store();
    match store.load("nope") {
        Err(TemplateError::NotFound { name, available }) => {
            assert_eq!(name, "nope");
            for b in BUILTINS {
                assert!(available.iter().any(|a| a == b), "{b}");
            }
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn validate_reports_every_issue() {
    let text = r#"
name = "bad"
colour = "red"

[[rules]]
match = { glob = "[a", min_size = "ten", name = "{x}_*" }
path = "{event}/x"
"#;
    let issues = parse_template(text).expect_err("invalid");
    assert_eq!(
        codes(&issues),
        BTreeSet::from([
            "unknown_key",
            "invalid_glob",
            "undeclared_variable",
            "invalid_size",
            "unsupported_in_this_version",
        ])
    );
    let at = |code: &str| {
        issues
            .iter()
            .find(|i| i.code == code)
            .unwrap()
            .location
            .clone()
    };
    assert_eq!(at("unknown_key"), "colour");
    assert_eq!(at("invalid_glob"), "rules[0].match.glob");
    assert_eq!(at("invalid_size"), "rules[0].match.min_size");
    assert_eq!(at("unsupported_in_this_version"), "rules[0].match.name");
    assert_eq!(at("undeclared_variable"), "rules[0].path");
    assert!(issues.iter().all(|i| i.severity == Severity::Error));
}

#[test]
fn pattern_and_category_issues_have_locations() {
    let text = r#"
name = "bad"
[[rules]]
match = { category = ["image", "nope"] }
path = "/abs"
[fallback]
path = "a\\b"
"#;
    let issues = parse_template(text).expect_err("invalid");
    let found: BTreeSet<(&str, &str)> = issues
        .iter()
        .map(|i| (i.code, i.location.as_str()))
        .collect();
    assert!(
        found.contains(&("unknown_category", "rules[0].match.category")),
        "{found:?}"
    );
    assert!(
        found.contains(&("path_escapes_dest", "rules[0].path")),
        "{found:?}"
    );
    assert!(
        found.contains(&("backslash_in_path", "fallback.path")),
        "{found:?}"
    );
}

#[test]
fn structural_errors() {
    let missing = parse_template("description = \"x\"\n").expect_err("invalid");
    assert!(
        missing
            .iter()
            .any(|i| i.code == "syntax" && i.location == "name")
    );
    assert!(
        missing
            .iter()
            .any(|i| i.code == "syntax" && i.location == "rules")
    );
    let both = parse_template(
        "name = \"x\"\n[[rules]]\npath = \"a\"\n[fallback]\naction = \"skip\"\npath = \"b\"\n",
    )
    .expect_err("invalid");
    assert!(
        both.iter().any(|i| i.location.starts_with("fallback")),
        "{both:?}"
    );
    let wrong_type = parse_template("name = 3\n[[rules]]\npath = \"a\"\n").expect_err("invalid");
    assert!(
        wrong_type.iter().any(|i| i.location == "name"),
        "{wrong_type:?}"
    );
}

#[test]
fn syntax_error_has_line_and_column() {
    let issues = parse_template("name = \n").expect_err("invalid");
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0].code, "syntax");
    assert_eq!(issues[0].line, Some(1));
    assert!(issues[0].column.is_some());
}

#[test]
fn warnings_do_not_fail() {
    let text = r#"
name = "w"
[vars.unused]
prompt = "never used"
[[rules]]
match = {}
path = "all"
[[rules]]
match = { category = "image" }
path = "never"
"#;
    let (_, warnings) = parse_template(text).unwrap();
    assert_eq!(
        codes(&warnings),
        BTreeSet::from(["unused_variable", "unreachable_rule"])
    );
    assert!(warnings.iter().all(|w| w.severity == Severity::Warning));
}

#[test]
fn matcher_semantics() {
    let t: Template = parse_template(
        r#"
name = "m"
[[rules]]
match = { glob = "IMG_*" }
path = "a"
[[rules]]
match = { extensions = ["PDF"] }
path = "b"
[[rules]]
match = { min_size = "1KiB" }
path = "c"
[[rules]]
match = { category = ["image", "video"] }
path = "d"
"#,
    )
    .unwrap()
    .0;
    let m = |i: usize| &t.rules[i].matcher;
    assert!(m(0).matches(OsStr::new("img_001.JPG"), Category::Image, 1));
    assert!(!m(0).matches(OsStr::new("x_img_001.JPG"), Category::Image, 1));
    assert!(m(1).matches(OsStr::new("a.pdf"), Category::Document, 1));
    assert!(!m(1).matches(OsStr::new("a.docx"), Category::Document, 1));
    assert!(!m(2).matches(OsStr::new("a"), Category::Other, 1023));
    assert!(m(2).matches(OsStr::new("a"), Category::Other, 1024));
    assert!(m(3).matches(OsStr::new("a.mp4"), Category::Video, 1));
    assert!(!m(3).matches(OsStr::new("a.mp3"), Category::Audio, 1));
    assert!(!m(0).is_catch_all());
}

#[test]
fn parse_size_table() {
    assert_eq!(parse_size("10MB"), Some(10_000_000));
    assert_eq!(parse_size("1.5GiB"), Some(1_610_612_736));
    assert_eq!(parse_size("512"), Some(512));
    assert_eq!(parse_size("1 kB"), Some(1000));
    assert_eq!(parse_size("2kib"), Some(2048));
    assert_eq!(parse_size("ten"), None);
    assert_eq!(parse_size("-1"), None);
    assert_eq!(parse_size(""), None);
    assert_eq!(parse_size("99999999999TB"), None);
}

#[test]
fn resolve_vars_rules() {
    let (_d, store) = empty_store();
    let trip = store.load("photos-trip").unwrap();
    match resolve_vars(&trip, &BTreeMap::new()) {
        Err(VarError::Missing(vars)) => {
            assert_eq!(vars.len(), 1);
            assert_eq!(vars[0].name, "event");
            assert!(!vars[0].prompt.is_empty());
        }
        other => panic!("unexpected {other:?}"),
    }
    let set = BTreeMap::from([("event".to_owned(), "Rome".to_owned())]);
    assert_eq!(resolve_vars(&trip, &set).unwrap()["event"], "Rome");
    let bad = BTreeMap::from([("x".to_owned(), "1".to_owned())]);
    assert!(matches!(resolve_vars(&trip, &bad), Err(VarError::Unknown(k)) if k == "x"));

    let with_default = parse_template(
        "name = \"d\"\n[vars.who]\ndefault = \"me\"\n[[rules]]\nmatch = {}\npath = \"{who}\"\n",
    )
    .unwrap()
    .0;
    assert_eq!(
        resolve_vars(&with_default, &BTreeMap::new()).unwrap()["who"],
        "me"
    );
}

#[test]
fn create_never_overwrites_and_checks_name() {
    let (_d, store) = empty_store();
    let path = store.create("trip", None).unwrap();
    assert!(path.is_file());
    assert_eq!(store.load("trip").unwrap().name, "trip");
    assert!(matches!(
        store.create("trip", None),
        Err(TemplateError::Exists(_))
    ));
    assert!(matches!(
        store.create("../x", None),
        Err(TemplateError::InvalidName(_))
    ));
    assert!(matches!(
        store.create("con", None),
        Err(TemplateError::InvalidName(_))
    ));
    assert!(matches!(
        store.create("", None),
        Err(TemplateError::InvalidName(_))
    ));
    assert!(matches!(
        store.create(&"a".repeat(65), None),
        Err(TemplateError::InvalidName(_))
    ));
    store.create("mine", Some("photos")).unwrap();
    let mine = store.load("mine").unwrap();
    let photos = store.load("photos").unwrap();
    assert_eq!(mine.name, "mine");
    assert_eq!(mine.rules.len(), photos.rules.len());
}
