//! Assignment files (`organize --assign`, M2b spec §8): which folder each
//! leftover file goes to, chosen by a person or an agent.
//!
//! Parsing checks the file on its own; resolving keys against the scanned
//! folder happens in the planner, which reports problems with the same
//! [`AssignIssue`] type.

use std::collections::HashMap;
use std::fmt;

use serde::de::{Deserializer, MapAccess, Visitor};
use serde::{Deserialize, Serialize};
use unicode_normalization::UnicodeNormalization;

use super::scan::unsafe_name;
use crate::names::sanitize_segment;

/// Largest assignment input read, in bytes.
pub const MAX_ASSIGN_BYTES: usize = 1 << 20;

/// One problem with an assignment file. All problems are reported together.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct AssignIssue {
    /// `syntax`, `duplicate_key`, `ambiguous_key`, `not_found`, `not_a_file`
    /// or `invalid_target`.
    pub code: &'static str,
    /// The key the problem is about, when there is one.
    pub key: Option<String>,
    /// Human explanation.
    pub message: String,
}

impl AssignIssue {
    /// A new issue.
    pub fn new(code: &'static str, key: Option<&str>, message: impl Into<String>) -> Self {
        AssignIssue {
            code,
            key: key.map(str::to_owned),
            message: message.into(),
        }
    }
}

/// One entry: a file key (relative to the source, `/`-separated) and its
/// target folder, as sanitized segments below the destination (empty: the
/// destination itself).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Assignment {
    /// The key, exactly as written.
    pub key: String,
    /// Sanitized, checked folder segments.
    pub segments: Vec<String>,
}

/// The parsed entries of an assignment file, in file order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Assignments {
    entries: Vec<Assignment>,
}

/// The `assign` object, in file order, duplicates kept.
struct EntryList(Vec<(String, String)>);

impl<'de> Deserialize<'de> for EntryList {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = EntryList;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an object of \"file\": \"folder\" strings")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<EntryList, A::Error> {
                let mut out = Vec::new();
                while let Some((k, v)) = map.next_entry::<String, String>()? {
                    out.push((k, v));
                }
                Ok(EntryList(out))
            }
        }
        d.deserialize_map(V)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Raw {
    version: u32,
    assign: EntryList,
}

fn syntax(message: impl Into<String>) -> Vec<AssignIssue> {
    vec![AssignIssue::new("syntax", None, message)]
}

fn looks_utf16(bytes: &[u8]) -> bool {
    if bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]) {
        return true;
    }
    let head = &bytes[..bytes.len().min(64)];
    if head.len() < 4 {
        return false;
    }
    let zero_at = |parity: usize| head.iter().skip(parity).step_by(2).all(|b| *b == 0);
    zero_at(0) || zero_at(1)
}

/// Why a raw target value is not a plain relative folder (spec §8.1).
fn value_problem(value: &str) -> Option<&'static str> {
    if value.is_empty() {
        return None;
    }
    let bytes = value.as_bytes();
    if value.contains('\\') {
        return Some("use / as the only separator (no \\ or UNC paths)");
    }
    if value.starts_with('/') {
        return Some("the folder must be relative to the destination");
    }
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Some("the folder must not start with a drive (C:)");
    }
    for segment in value.split('/') {
        match segment {
            "" => return Some("the folder has an empty segment (`//` or a trailing /)"),
            "." | ".." | "~" => return Some("`.`, `..` and `~` are not allowed as folder names"),
            _ => {}
        }
    }
    None
}

impl Assignments {
    /// Parse an assignment file. `Err` holds fatal problems (encoding, JSON,
    /// shape, version). Per-entry problems come back next to the valid
    /// entries; the entries they concern are left out.
    pub fn parse(bytes: &[u8]) -> Result<(Assignments, Vec<AssignIssue>), Vec<AssignIssue>> {
        if looks_utf16(bytes) {
            return Err(syntax(
                "the file is UTF-16; save it as UTF-8 (in PowerShell: Out-File -Encoding utf8)",
            ));
        }
        let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
        let text = std::str::from_utf8(bytes)
            .map_err(|e| syntax(format!("the file is not valid UTF-8: {e}")))?;
        let raw: Raw = serde_json::from_str(text).map_err(|e| syntax(e.to_string()))?;
        if raw.version != 1 {
            return Err(syntax(format!(
                "unsupported version {}; this dirust reads version 1",
                raw.version
            )));
        }
        let mut issues = Vec::new();
        let mut entries = Vec::new();
        let mut seen: HashMap<String, String> = HashMap::new();
        for (key, value) in raw.assign.0 {
            let nfc: String = key.nfc().collect();
            if let Some(first) = seen.get(&nfc) {
                let message = if *first == key {
                    "this key appears twice".to_owned()
                } else {
                    format!("this key names the same file as `{first}`")
                };
                issues.push(AssignIssue::new("duplicate_key", Some(&key), message));
                continue;
            }
            seen.insert(nfc, key.clone());
            if let Some(problem) = value_problem(&value) {
                issues.push(AssignIssue::new(
                    "invalid_target",
                    Some(&key),
                    format!("`{value}`: {problem}"),
                ));
                continue;
            }
            let segments: Vec<String> = if value.is_empty() {
                Vec::new()
            } else {
                value.split('/').map(sanitize_segment).collect()
            };
            if let Some(bad) = segments.iter().find(|s| unsafe_name(s)) {
                issues.push(AssignIssue::new(
                    "invalid_target",
                    Some(&key),
                    format!(
                        "`{bad}` would be a hidden, `~`, temporary, project or bundle folder; pick another name"
                    ),
                ));
                continue;
            }
            entries.push(Assignment { key, segments });
        }
        Ok((Assignments { entries }, issues))
    }

    /// Entries in file order.
    pub fn iter(&self) -> impl Iterator<Item = &Assignment> {
        self.entries.iter()
    }

    /// Number of valid entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether there are no valid entries.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}
