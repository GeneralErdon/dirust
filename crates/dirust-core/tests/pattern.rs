#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;

use dirust_core::classify::Category;
use dirust_core::names::FolderLanguage;
use dirust_core::template::pattern::{PathPattern, RenderCtx, RenderError};
use jiff::civil::date;

fn ctx<'a>(lang: FolderLanguage, vars: &'a BTreeMap<String, String>) -> RenderCtx<'a> {
    RenderCtx {
        date: Some(date(2024, 3, 5)),
        category: Category::Image,
        lang,
        ext: Some("jpg"),
        stem: Some("photo"),
        vars,
    }
}

fn render(text: &str, c: &RenderCtx<'_>) -> Vec<String> {
    PathPattern::parse(text).unwrap().render(c).unwrap()
}

fn vars(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

#[test]
fn parses_and_renders_date_paths() {
    let v = BTreeMap::new();
    let p = "{year}/{month:02}-{month_name}";
    assert_eq!(
        render(p, &ctx(FolderLanguage::Es, &v)),
        ["2024", "03-marzo"]
    );
    assert_eq!(
        render(p, &ctx(FolderLanguage::En, &v)),
        ["2024", "03-March"]
    );
    assert_eq!(
        render("{month}/{day}", &ctx(FolderLanguage::En, &v)),
        ["3", "5"]
    );
}

#[test]
fn ext_renders_lowercase() {
    let v = BTreeMap::new();
    assert_eq!(
        render("{category}/{ext}", &ctx(FolderLanguage::En, &v)),
        ["Images", "jpg"]
    );
}

#[test]
fn fixed_category_placeholder() {
    let v = vars(&[("event", "Rome")]);
    assert_eq!(
        render(
            "{year}/{event}/{category.video}",
            &ctx(FolderLanguage::Es, &v)
        ),
        ["2024", "Rome", "Vídeos"]
    );
}

#[test]
fn variables_are_sanitized() {
    for (value, want) in [("../../etc", ".._.._etc"), ("a/b", "a_b"), ("", "_")] {
        let v = vars(&[("event", value)]);
        let out = render("{event}", &ctx(FolderLanguage::En, &v));
        assert_eq!(out, [want], "value {value:?}");
        assert_ne!(out[0], "..");
    }
}

#[test]
fn literal_braces() {
    let v = BTreeMap::new();
    assert_eq!(
        render("{{x}}/{year}", &ctx(FolderLanguage::En, &v)),
        ["{x}", "2024"]
    );
}

#[test]
fn parse_errors_have_codes() {
    let cases = [
        ("/abs", "path_escapes_dest"),
        ("C:/x", "path_escapes_dest"),
        ("a/../b", "path_escapes_dest"),
        ("./a", "path_escapes_dest"),
        ("\\\\srv/share", "path_escapes_dest"),
        ("a\\b", "backslash_in_path"),
        ("a//b", "empty_path"),
        ("", "empty_path"),
        ("{month:3}", "bad_format_spec"),
        ("{month:02x}", "bad_format_spec"),
        ("{category:02}", "bad_format_spec"),
        ("{category.nope}", "unknown_category"),
        ("{year", "syntax"),
        ("x}", "syntax"),
        ("{}", "syntax"),
        ("{Year}", "unknown_placeholder"),
        ("{year.x}", "unknown_placeholder"),
    ];
    for (text, code) in cases {
        let issues = PathPattern::parse(text).expect_err(text);
        assert!(
            issues.iter().any(|i| i.code == code),
            "{text:?}: want {code}, got {issues:?}"
        );
    }
}

#[test]
fn variables_and_flags_are_reported() {
    let p = PathPattern::parse("{year}/{event}/{stem}").unwrap();
    assert_eq!(p.variables().collect::<Vec<_>>(), ["event"]);
    assert!(p.uses_name());
    assert!(p.has_date());
    let q = PathPattern::parse("{category}").unwrap();
    assert!(!q.uses_name());
    assert!(!q.has_date());
}

#[test]
fn shape_matches_any_date() {
    let v = BTreeMap::new();
    let c = ctx(FolderLanguage::En, &v);
    let p = PathPattern::parse("{year}/{month:02}-{month_name}").unwrap();
    let f = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    assert!(p.matches_shape(&f(&["2019", "11-November"]), &c));
    assert!(p.matches_shape(&f(&["2019", "11-november"]), &c));
    assert!(!p.matches_shape(&f(&["2019", "13-November"]), &c));
    assert!(!p.matches_shape(&f(&["19", "11-November"]), &c));
    assert!(!p.matches_shape(&f(&["2019", "1-January"]), &c));
    assert!(!p.matches_shape(&f(&["2019"]), &c));
    let unpadded = PathPattern::parse("{year}/{month}").unwrap();
    assert!(unpadded.matches_shape(&f(&["2019", "1"]), &c));
    assert!(unpadded.matches_shape(&f(&["2019", "12"]), &c));
    assert!(!unpadded.matches_shape(&f(&["2019", "01"]), &c));
}

#[test]
fn shape_requires_exact_non_date_segments() {
    let v = BTreeMap::new();
    let c = ctx(FolderLanguage::En, &v);
    let p = PathPattern::parse("{category}/{year}").unwrap();
    let f = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    assert!(p.matches_shape(&f(&["images", "2020"]), &c));
    assert!(!p.matches_shape(&f(&["Videos", "2020"]), &c));
}

#[test]
fn shape_of_spanish_month_names() {
    let v = BTreeMap::new();
    let c = ctx(FolderLanguage::Es, &v);
    let p = PathPattern::parse("{year}/{month:02}-{month_name}").unwrap();
    let f = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    assert!(p.matches_shape(&f(&["2019", "09-septiembre"]), &c));
    assert!(!p.matches_shape(&f(&["2019", "09-September"]), &c));
}

#[test]
fn render_without_date_errors() {
    let v = BTreeMap::new();
    let mut c = ctx(FolderLanguage::En, &v);
    c.date = None;
    assert_eq!(
        PathPattern::parse("{year}").unwrap().render(&c),
        Err(RenderError::MissingDate)
    );
    c.stem = None;
    assert_eq!(
        PathPattern::parse("{stem}").unwrap().render(&c),
        Err(RenderError::MissingName)
    );
    assert_eq!(
        PathPattern::parse("{who}").unwrap().render(&c),
        Err(RenderError::MissingVariable("who".to_owned()))
    );
}

#[test]
fn missing_extension_renders_underscore() {
    let v = BTreeMap::new();
    let mut c = ctx(FolderLanguage::En, &v);
    c.ext = None;
    assert_eq!(render("{ext}", &c), ["_"]);
}

#[test]
fn trailing_dot_literal_still_matches_shape() {
    let v = BTreeMap::new();
    let c = ctx(FolderLanguage::En, &v);
    let p = PathPattern::parse("{year}.").unwrap();
    assert_eq!(p.render(&c).unwrap(), ["2024"]);
    assert!(p.matches_shape(&["2019".to_owned()], &c));
}
