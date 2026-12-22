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
            captures: &[],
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
match = { glob = "[a", min_size = "ten", name = "{x" }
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
            "invalid_name_pattern",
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
    assert_eq!(at("invalid_name_pattern"), "rules[0].match.name");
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

const INVOICE_TEMPLATE: &str = r#"
name = "mine"

[[rules]]
match = { name = "Invoice_{supplier}_{year:d4}-{month:d2}", extensions = ["pdf"] }
path  = "Invoices/{supplier}/{year}"

[[rules]]
match = { name = "{year:d4}-{month:d2}-{day:d2} {event}", category = "image" }
path  = "{year}/{event}"
"#;

#[test]
fn name_match_is_supported() {
    let (_t, warnings) = parse_template(INVOICE_TEMPLATE).unwrap();
    assert!(warnings.is_empty(), "{warnings:?}");
}

#[test]
fn capture_used_in_other_rule_is_undeclared() {
    let text = r#"
name = "x"
[[rules]]
match = { name = "{supplier}_{n:d2}" }
path = "{supplier}"
[[rules]]
match = { category = "image" }
path = "{supplier}"
[fallback]
path = "{n}"
"#;
    let issues = parse_template(text).unwrap_err();
    let undeclared: Vec<&str> = issues
        .iter()
        .filter(|i| i.code == "undeclared_variable")
        .map(|i| i.location.as_str())
        .collect();
    assert_eq!(undeclared, ["rules[1].path", "fallback.path"]);
}

#[test]
fn capture_shadows_variable_is_reported() {
    let text = r#"
name = "x"
[vars.event]
[[rules]]
match = { name = "{event}_{n:d2}" }
path = "{event}"
"#;
    let issues = parse_template(text).unwrap_err();
    let issue = issues
        .iter()
        .find(|i| i.code == "capture_shadows_variable")
        .unwrap();
    assert_eq!(issue.location, "rules[0].match.name");
}

#[test]
fn path_month_without_month_capture_is_incomplete() {
    for path in ["{year}/{month}", "{year}/{month_name}", "{year}/{day}"] {
        let text = format!(
            "name = \"x\"\n[[rules]]\nmatch = {{ name = \"{{year:d4}}_{{w}}\" }}\npath = \"{path}\"\n"
        );
        let issues = parse_template(&text).unwrap_err();
        let issue = issues
            .iter()
            .find(|i| i.code == "date_capture_incomplete")
            .unwrap_or_else(|| panic!("{path}: {issues:?}"));
        assert_eq!(issue.location, "rules[0].path");
    }
    // With the captures, the same paths are fine.
    let ok = "name = \"x\"\n[[rules]]\nmatch = { name = \"{year:d4}-{month:d2}-{day:d2}_{w}\" }\npath = \"{year}/{month_name}/{day}/{w}\"\n";
    parse_template(ok).unwrap();
}

#[test]
fn match_star_is_catch_all() {
    let text = r#"
name = "x"
[[rules]]
match = { name = "*" }
path = "a"
[[rules]]
match = { category = "image" }
path = "b"
"#;
    let (_t, warnings) = parse_template(text).unwrap();
    assert_eq!(codes(&warnings), BTreeSet::from(["unreachable_rule"]));
}

#[test]
fn name_pattern_issue_location() {
    let text = "name = \"x\"\n[[rules]]\nmatch = { name = \"{a}{b}\" }\npath = \"a\"\n";
    let issues = parse_template(text).unwrap_err();
    assert_eq!(issues.len(), 1, "{issues:?}");
    assert_eq!(issues[0].code, "ambiguous_split");
    assert_eq!(issues[0].location, "rules[0].match.name");
}

#[test]
fn matcher_returns_captures() {
    let (t, _) = parse_template(INVOICE_TEMPLATE).unwrap();
    let name = OsStr::new("Invoice_Acme_2024-03.pdf");
    let stem = dirust_core::template::name_pattern::nfc_chars("Invoice_Acme_2024-03");
    let caps = t.rules[0]
        .matcher
        .match_captures(name, Some(&stem), Category::Document, 1, 2027)
        .unwrap();
    assert_eq!(caps.values, vec![("supplier", "Acme".to_owned())]);
    assert_eq!(caps.date, Some(jiff::civil::date(2024, 3, 1)));
    assert!(t.rules[0].captures_date());
    // Wrong extension: no match.
    assert!(
        t.rules[0]
            .matcher
            .match_captures(
                OsStr::new("Invoice_Acme_2024-03.txt"),
                Some(&stem),
                Category::Document,
                1,
                2027
            )
            .is_none()
    );
    // The bool wrapper agrees.
    assert!(t.rules[0].matcher.matches(name, Category::Document, 1));
}

#[test]
fn path_with_name_class_names_padding_syntax() {
    let text = "name = \"x\"\n[[rules]]\nmatch = {}\npath = \"{month:d2}\"\n";
    let issues = parse_template(text).unwrap_err();
    let issue = issues
        .iter()
        .find(|i| i.location == "rules[0].path")
        .unwrap();
    assert_eq!(issue.code, "syntax");
    assert!(issue.message.contains(":02"), "{}", issue.message);
}

#[cfg(target_os = "linux")]
#[test]
fn non_utf8_never_matches_name_rule() {
    use std::os::unix::ffi::OsStrExt;
    let text = "name = \"x\"\n[[rules]]\nmatch = { name = \"{w}\" }\npath = \"{w}\"\n[[rules]]\nmatch = { name = \"*\" }\npath = \"all\"\n";
    let (t, _) = parse_template(text).unwrap();
    let name = OsStr::from_bytes(b"caf\xe9.jpg");
    assert!(
        t.rules[0]
            .matcher
            .match_captures(name, None, Category::Image, 1, 2027)
            .is_none()
    );
    assert!(
        t.rules[1]
            .matcher
            .match_captures(name, None, Category::Image, 1, 2027)
            .is_some()
    );
}
