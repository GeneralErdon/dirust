#![allow(clippy::unwrap_used, clippy::expect_used)]

use dirust_core::organize::assign::{AssignIssue, Assignments};

fn ok(json: &str) -> (Assignments, Vec<AssignIssue>) {
    Assignments::parse(json.as_bytes()).unwrap()
}

fn fatal(bytes: &[u8]) -> Vec<AssignIssue> {
    Assignments::parse(bytes).unwrap_err()
}

fn entry_codes(json: &str) -> Vec<(&'static str, Option<String>)> {
    ok(json).1.into_iter().map(|i| (i.code, i.key)).collect()
}

#[test]
fn valid_file_parses_in_order() {
    let (a, issues) = ok(
        r#"{"version": 1, "assign": {"z.jpg": "Memories/Ana's birthday", "old/scan 3.pdf": "Work/Contracts", "a.txt": "x"}}"#,
    );
    assert!(issues.is_empty());
    let got: Vec<(&str, Vec<&str>)> = a
        .iter()
        .map(|e| {
            (
                e.key.as_str(),
                e.segments.iter().map(String::as_str).collect(),
            )
        })
        .collect();
    assert_eq!(
        got,
        [
            ("z.jpg", vec!["Memories", "Ana's birthday"]),
            ("old/scan 3.pdf", vec!["Work", "Contracts"]),
            ("a.txt", vec!["x"]),
        ]
    );
    assert_eq!(a.len(), 3);
}

#[test]
fn exact_duplicate_key_is_reported() {
    let got = entry_codes(r#"{"version": 1, "assign": {"a.jpg": "x", "a.jpg": "y"}}"#);
    assert_eq!(got, [("duplicate_key", Some("a.jpg".to_owned()))]);
}

#[test]
fn nfc_duplicate_key_is_reported() {
    let json =
        "{\"version\": 1, \"assign\": {\"caf\u{e9}.jpg\": \"x\", \"cafe\u{301}.jpg\": \"y\"}}";
    let got = entry_codes(json);
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].0, "duplicate_key");
}

#[test]
fn unknown_top_level_key_is_syntax() {
    let issues = fatal(br#"{"version": 1, "assigns": {"a": "b"}}"#);
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0].code, "syntax");
    assert!(
        issues[0].message.contains("assigns"),
        "{}",
        issues[0].message
    );
}

#[test]
fn missing_assign_is_syntax() {
    assert_eq!(fatal(br#"{"version": 1}"#)[0].code, "syntax");
}

#[test]
fn version_2_is_syntax() {
    let issues = fatal(br#"{"version": 2, "assign": {}}"#);
    assert_eq!(issues[0].code, "syntax");
    assert!(issues[0].message.contains("version"));
}

#[test]
fn non_string_value_is_syntax() {
    assert_eq!(
        fatal(br#"{"version": 1, "assign": {"a": 3}}"#)[0].code,
        "syntax"
    );
}

#[test]
fn bom_is_accepted() {
    let mut bytes = vec![0xEF, 0xBB, 0xBF];
    bytes.extend_from_slice(br#"{"version": 1, "assign": {"a.jpg": "x"}}"#);
    let (a, issues) = Assignments::parse(&bytes).unwrap();
    assert!(issues.is_empty());
    assert_eq!(a.len(), 1);
}

#[test]
fn utf16_is_named() {
    let text = r#"{"version": 1, "assign": {"a.jpg": "x"}}"#;
    let mut le = vec![0xFF, 0xFE];
    for unit in text.encode_utf16() {
        le.extend_from_slice(&unit.to_le_bytes());
    }
    let issues = fatal(&le);
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0].code, "syntax");
    assert!(issues[0].message.contains("UTF-16"));
    // Without a BOM: every other byte is zero.
    let bare: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
    assert!(fatal(&bare)[0].message.contains("UTF-16"));
}

#[test]
fn bad_values_are_invalid_target() {
    let bad = [
        "..",
        "a/../b",
        ".",
        "~/x",
        "/abs",
        "C:x",
        "\\\\srv\\x",
        "a\\b",
        "a//b",
        "a/",
        ".hidden",
        "Makefile",
        "X.app",
        ".dirust-tmp-1",
        "Work/package.JSON",
        "Makefile.",
    ];
    for value in bad {
        let json = serde_json::json!({"version": 1, "assign": {"k.jpg": value}}).to_string();
        let got = entry_codes(&json);
        assert_eq!(
            got,
            [("invalid_target", Some("k.jpg".to_owned()))],
            "value {value:?}"
        );
    }
}

#[test]
fn values_are_sanitized() {
    let (a, issues) = ok(r#"{"version": 1, "assign": {"k": "Work/a:b "}}"#);
    assert!(issues.is_empty(), "{issues:?}");
    let seg = &a.iter().next().unwrap().segments;
    assert_eq!(seg[0], "Work");
    assert_ne!(seg[1], "a:b ");
}

#[test]
fn all_issues_reported_together() {
    let got = entry_codes(
        r#"{"version": 1, "assign": {"a": "..", "b": "/x", "c": ".git", "d": "fine"}}"#,
    );
    assert_eq!(got.len(), 3);
    assert!(got.iter().all(|(c, _)| *c == "invalid_target"));
}

#[test]
fn bad_entries_are_left_out() {
    let (a, issues) = ok(r#"{"version": 1, "assign": {"a": "..", "d": "fine"}}"#);
    assert_eq!(issues.len(), 1);
    assert_eq!(a.iter().map(|e| e.key.as_str()).collect::<Vec<_>>(), ["d"]);
}

#[test]
fn empty_value_is_root() {
    let (a, issues) = ok(r#"{"version": 1, "assign": {"a.jpg": ""}}"#);
    assert!(issues.is_empty());
    assert!(a.iter().next().unwrap().segments.is_empty());
}

#[test]
fn not_utf8_is_syntax() {
    assert_eq!(
        fatal(b"{\"version\": 1, \"assign\": {\"\xff\": \"x\"}}")[0].code,
        "syntax"
    );
}
