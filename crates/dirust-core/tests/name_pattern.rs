#![allow(clippy::unwrap_used, clippy::expect_used)]

use dirust_core::template::name_pattern::{NamePattern, fold, nfc_chars};
use jiff::civil::date;

const MAX_YEAR: i16 = 2027;

fn pat(text: &str) -> NamePattern {
    NamePattern::parse(text).unwrap_or_else(|e| panic!("{text}: {e:?}"))
}

fn values(p: &NamePattern, stem: &str) -> Option<Vec<(String, String)>> {
    let chars = nfc_chars(stem);
    p.match_stem(&chars, MAX_YEAR).map(|c| {
        c.values
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v))
            .collect()
    })
}

fn codes(text: &str) -> Vec<&'static str> {
    match NamePattern::parse(text) {
        Ok(_) => Vec::new(),
        Err(issues) => issues.into_iter().map(|i| i.code).collect(),
    }
}

fn kv(k: &str, v: &str) -> (String, String) {
    (k.to_owned(), v.to_owned())
}

#[test]
fn literal_match_is_case_insensitive() {
    let p = pat("IMG_{n:d4}");
    assert_eq!(values(&p, "img_0042"), Some(vec![kv("n", "0042")]));
}

#[test]
fn anchored_both_ends() {
    let p = pat("IMG_{n:d4}");
    assert_eq!(values(&p, "IMG_00420"), None);
    assert_eq!(values(&p, "XIMG_0042"), None);
}

#[test]
fn shortest_leftmost_with_backtracking() {
    let p = pat("{supplier}_{year:d4}*");
    let chars = nfc_chars("Acme_Corp_2024_03");
    let caps = p.match_stem(&chars, MAX_YEAR).unwrap();
    assert_eq!(caps.values, vec![("supplier", "Acme_Corp".to_owned())]);
    assert_eq!(caps.date, Some(date(2024, 1, 1)));
}

#[test]
fn star_is_shortest() {
    assert!(codes("{a:a}*").contains(&"ambiguous_split"));
    let p = pat("x*{n:d2}");
    assert_eq!(values(&p, "xab12"), Some(vec![kv("n", "12")]));
}

#[test]
fn question_mark_is_one_char() {
    let p = pat("?{n:d1}");
    assert_eq!(values(&p, "é5"), Some(vec![kv("n", "5")]));
    let q = pat("?");
    assert_eq!(values(&q, "İ"), Some(Vec::new()));
    assert_eq!(values(&q, "ab"), None);
}

#[test]
fn fold_keeps_char_counts() {
    assert_eq!(fold('İ'), 'İ');
    assert_eq!(fold('A'), 'a');
    assert_eq!(fold('Σ'), 'σ');
}

#[test]
fn date_capture_backtracks_out_of_range() {
    let p = pat("*{year:d4}*");
    let chars = nfc_chars("IMG_1234_2023");
    let caps = p.match_stem(&chars, MAX_YEAR).unwrap();
    assert_eq!(caps.date, Some(date(2023, 1, 1)));
}

#[test]
fn invalid_day_does_not_match() {
    let p = pat("{year:d4}-{month:d2}-{day:d2}");
    assert!(p.match_stem(&nfc_chars("2023-02-29"), MAX_YEAR).is_none());
    let caps = p.match_stem(&nfc_chars("2024-02-29"), MAX_YEAR).unwrap();
    assert_eq!(caps.date, Some(date(2024, 2, 29)));
    assert!(caps.values.is_empty());
}

#[test]
fn year_bounds() {
    let p = pat("{year:d4}");
    let m = |s: &str| p.match_stem(&nfc_chars(s), MAX_YEAR).is_some();
    assert!(!m("1899"));
    assert!(m("1900"));
    assert!(m(&MAX_YEAR.to_string()));
    assert!(!m(&(MAX_YEAR + 1).to_string()));
}

#[test]
fn month_and_day_ranges_are_checked() {
    let p = pat("{year:d4}{month:d2}{day:d2}");
    let m = |s: &str| p.match_stem(&nfc_chars(s), MAX_YEAR).is_some();
    assert!(m("20240131"));
    assert!(!m("20241301"));
    assert!(!m("20240001"));
    assert!(!m("20240100"));
    assert!(!m("20240132"));
}

#[test]
fn nfd_input_matches_and_captures_nfc() {
    let p = pat("{w:a}");
    let got = values(&p, "Cafe\u{301}").unwrap();
    assert_eq!(got, vec![kv("w", "Café")]);
    assert_eq!(got[0].1.chars().count(), 4);
}

#[test]
fn parse_errors() {
    let long = "a".repeat(257);
    let many: String = (0..17).map(|i| format!("{{c{i}:d1}}_")).collect();
    let cases: &[(&str, &str)] = &[
        ("{", "invalid_name_pattern"),
        ("}", "invalid_name_pattern"),
        ("{}", "invalid_name_pattern"),
        ("{A}", "invalid_name_pattern"),
        ("{a:x}", "invalid_name_pattern"),
        ("{a:d0}", "invalid_name_pattern"),
        ("{a:d10}", "invalid_name_pattern"),
        (&long, "invalid_name_pattern"),
        (&many, "invalid_name_pattern"),
        ("{a}{b}", "ambiguous_split"),
        ("{a}*", "ambiguous_split"),
        ("*{a:d}", "ambiguous_split"),
        ("{a:d}{b:d}", "ambiguous_split"),
        ("{a}_{a}", "duplicate_capture"),
        ("{category}", "capture_shadows_placeholder"),
        ("{ext}", "capture_shadows_placeholder"),
        ("{stem}", "capture_shadows_placeholder"),
        ("{month_name}", "capture_shadows_placeholder"),
        ("{year:d2}", "year_not_4_digits"),
        ("{year}", "year_not_4_digits"),
        ("{year:d4}{month}", "date_capture_not_digits"),
        ("{year:d4}{month:d}", "date_capture_not_digits"),
        ("{year:d4}{month:d3}", "date_capture_not_digits"),
        ("{month:d2}", "date_capture_incomplete"),
        ("{year:d4}{day:d2}", "date_capture_incomplete"),
        ("{month:02}", "invalid_name_pattern"),
    ];
    for (text, code) in cases {
        let got = codes(text);
        assert!(got.contains(code), "{text}: expected {code}, got {got:?}");
    }
    assert!(codes("{a:a}{b:d}").is_empty());
    assert!(codes("{a:d}{b:a}").is_empty());
    assert!(codes("{year:d4}{month:d2}{day:d2}").is_empty());
    assert!(codes(&"a".repeat(256)).is_empty());
    let sixteen: String = (0..16).map(|i| format!("{{c{i}:d1}}_")).collect();
    assert!(codes(&sixteen).is_empty());
}

#[test]
fn padding_form_names_class_syntax() {
    let issues = NamePattern::parse("{month:02}").unwrap_err();
    assert!(
        issues.iter().any(|i| i.message.contains("d2")),
        "{issues:?}"
    );
}

#[test]
fn star_runs_merge() {
    assert_eq!(pat("a**b"), pat("a*b"));
    assert_eq!(pat("a***"), pat("a*"));
}

#[test]
fn braces_escape() {
    let p = pat("{{x}}");
    assert_eq!(values(&p, "{x}"), Some(Vec::new()));
    assert_eq!(values(&p, "x"), None);
}

#[test]
fn hostile_pattern_is_linear() {
    let mut text = "*a".repeat(60);
    text.push_str("*b");
    let p = pat(&text);
    let tokens = text.chars().count();
    let stem: Vec<char> = std::iter::repeat_n('a', 255).collect();
    let (got, visits) = p.match_stem_counting(&stem, MAX_YEAR);
    assert!(got.is_none());
    let bound = 2 * (tokens + 1) * (stem.len() + 1);
    assert!(visits <= bound, "{visits} > {bound}");
}

#[test]
fn hostile_capture_pattern_is_linear() {
    let mut text = String::new();
    for i in 0..15 {
        text.push_str(&format!("{{c{i}}}a"));
    }
    text.push('b');
    let p = pat(&text);
    let stem: Vec<char> = std::iter::repeat_n('a', 255).collect();
    let (got, visits) = p.match_stem_counting(&stem, MAX_YEAR);
    assert!(got.is_none());
    // Each capture expands to Open, One, Many and Close.
    let tokens = 15 * 5 + 1;
    let bound = 2 * (tokens + 1) * (stem.len() + 1);
    assert!(visits <= bound, "{visits} > {bound}");
}

#[test]
fn nfd_literal_in_pattern_matches_nfc_stem() {
    let p = pat("Cafe\u{301}_{n:d1}");
    assert_eq!(values(&p, "Café_1"), Some(vec![kv("n", "1")]));
}

#[test]
fn literal_star_name_is_match_all() {
    assert!(pat("*").is_match_all());
    assert!(pat("**").is_match_all());
    assert!(!pat("*a").is_match_all());
    assert_eq!(values(&pat("*"), ""), Some(Vec::new()));
}

#[test]
fn capture_names_and_date_captures() {
    let p = pat("{supplier}_{year:d4}-{month:d2}");
    assert_eq!(
        p.capture_names().collect::<Vec<_>>(),
        ["supplier", "year", "month"]
    );
    let d = p.date_captures();
    assert!(d.year && d.month && !d.day);
}

#[test]
fn class_digit_and_alpha() {
    let p = pat("{w:a}{n:d}");
    assert_eq!(
        values(&p, "Beach42"),
        Some(vec![kv("w", "Beach"), kv("n", "42")])
    );
    assert_eq!(values(&p, "Beach"), None);
    assert_eq!(values(&p, "42"), None);
    // Non-ASCII digits are not `d`.
    assert_eq!(values(&pat("{n:d}"), "٤٢"), None);
}

#[test]
fn leading_zeros_in_dates() {
    let p = pat("{year:d4}_{month:d1}");
    let caps = p.match_stem(&nfc_chars("2024_7"), MAX_YEAR).unwrap();
    assert_eq!(caps.date, Some(date(2024, 7, 1)));
}
