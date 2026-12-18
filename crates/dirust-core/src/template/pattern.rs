//! Template path patterns: `{year}/{month:02}-{month_name}`.
//!
//! A small hand-written tokenizer (no regex). Segments are split on `/`; each
//! segment is a list of literal text and placeholders. Rendering sanitizes
//! every segment; shape matching treats date placeholders as wildcards.

use std::collections::BTreeMap;

use jiff::civil::Date;

use crate::classify::Category;
use crate::names::{FolderLanguage, folder_key, is_forbidden_char, sanitize_segment};

/// A parsed template path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathPattern {
    segments: Vec<Segment>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Segment {
    parts: Vec<Part>,
}

/// Zero-padding width from `{x:0N}`.
type Pad = Option<usize>;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Part {
    Lit(String),
    Year(Pad),
    Month(Pad),
    Day(Pad),
    MonthName,
    Category,
    FixedCategory(Category),
    Ext,
    Stem,
    Var(String),
}

impl Part {
    fn is_date(&self) -> bool {
        matches!(
            self,
            Part::Year(_) | Part::Month(_) | Part::Day(_) | Part::MonthName
        )
    }
}

/// Values a pattern is rendered with.
#[derive(Debug, Clone, Copy)]
pub struct RenderCtx<'a> {
    /// Effective date of the file, when computed.
    pub date: Option<Date>,
    /// The file's category.
    pub category: Category,
    /// Language of folder and month names.
    pub lang: FolderLanguage,
    /// Lowercase extension; `None` when the file has none.
    pub ext: Option<&'a str>,
    /// File name without its last extension; `None` when not valid UTF-8.
    pub stem: Option<&'a str>,
    /// Resolved template variables.
    pub vars: &'a BTreeMap<String, String>,
    /// Values captured from the file name by the rule's `match.name`; they
    /// win over `vars`.
    pub captures: &'a [(&'a str, String)],
}

/// A rendered pattern.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rendered {
    /// Sanitized segments.
    pub segments: Vec<String>,
    /// Whether sanitization changed any segment.
    pub changed: bool,
    /// Per segment: whether it holds text taken from the file name (a
    /// capture, `{stem}` or `{ext}`), which must pass the unsafe-name check.
    pub captured: Vec<bool>,
}

/// A problem in a pattern's text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatternIssue {
    /// Stable issue code (spec §6.8).
    pub code: &'static str,
    /// Human explanation.
    pub message: String,
}

impl PatternIssue {
    pub(crate) fn new(code: &'static str, message: impl Into<String>) -> PatternIssue {
        PatternIssue {
            code,
            message: message.into(),
        }
    }
}

/// Why a pattern could not be rendered for a file.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RenderError {
    /// A date placeholder without a date.
    #[error("the pattern needs a date")]
    MissingDate,
    /// `{stem}` for a name that is not valid UTF-8.
    #[error("the pattern needs the file name as text")]
    MissingName,
    /// A variable without a value.
    #[error("variable `{0}` has no value")]
    MissingVariable(String),
}

const DATE_KINDS: [&str; 3] = ["year", "month", "day"];

impl PathPattern {
    /// Parse `text`, collecting every issue found.
    pub fn parse(text: &str) -> Result<PathPattern, Vec<PatternIssue>> {
        let mut issues = Vec::new();
        if text.is_empty() {
            return Err(vec![PatternIssue::new("empty_path", "the path is empty")]);
        }
        let bytes = text.as_bytes();
        let drive = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
        if text.starts_with('/') || text.starts_with('\\') || drive {
            return Err(vec![PatternIssue::new(
                "path_escapes_dest",
                "the path must be relative to the destination (no leading /, \\, drive or UNC prefix)",
            )]);
        }
        if text.contains('\\') {
            issues.push(PatternIssue::new(
                "backslash_in_path",
                "use / as the only path separator",
            ));
        }
        let mut segments = Vec::new();
        for raw in text.split('/') {
            if raw.is_empty() {
                issues.push(PatternIssue::new(
                    "empty_path",
                    "the path has an empty segment (`//` or a trailing /)",
                ));
                continue;
            }
            if raw == "." || raw == ".." {
                issues.push(PatternIssue::new(
                    "path_escapes_dest",
                    format!("segment `{raw}` is not allowed"),
                ));
                continue;
            }
            if let Some(segment) = parse_segment(raw, &mut issues) {
                segments.push(segment);
            }
        }
        if issues.is_empty() {
            Ok(PathPattern { segments })
        } else {
            Err(issues)
        }
    }

    /// Names of the template variables the pattern uses, in order.
    pub fn variables(&self) -> impl Iterator<Item = &str> {
        self.parts().filter_map(|p| match p {
            Part::Var(name) => Some(name.as_str()),
            _ => None,
        })
    }

    /// Whether the pattern uses `{stem}` or `{ext}`.
    pub fn uses_name(&self) -> bool {
        self.parts().any(|p| matches!(p, Part::Stem | Part::Ext))
    }

    /// Whether the pattern uses (`{month}` or `{month_name}`, `{day}`).
    pub fn uses_month_day(&self) -> (bool, bool) {
        let month = self
            .parts()
            .any(|p| matches!(p, Part::Month(_) | Part::MonthName));
        let day = self.parts().any(|p| matches!(p, Part::Day(_)));
        (month, day)
    }

    /// Whether the pattern uses a date placeholder.
    pub fn has_date(&self) -> bool {
        self.parts().any(Part::is_date)
    }

    fn parts(&self) -> impl Iterator<Item = &Part> {
        self.segments.iter().flat_map(|s| s.parts.iter())
    }

    /// Render every segment, sanitized.
    pub fn render(&self, ctx: &RenderCtx<'_>) -> Result<Vec<String>, RenderError> {
        self.render_checked(ctx).map(|r| r.segments)
    }

    /// Like [`PathPattern::render`], also telling whether sanitization changed
    /// any segment and which segments hold text from the file name.
    pub fn render_checked(&self, ctx: &RenderCtx<'_>) -> Result<Rendered, RenderError> {
        let mut changed = false;
        let mut segments = Vec::with_capacity(self.segments.len());
        let mut captured = Vec::with_capacity(self.segments.len());
        for segment in &self.segments {
            let mut raw = String::new();
            for part in &segment.parts {
                render_part(part, ctx, &mut raw)?;
            }
            captured.push(segment.parts.iter().any(|p| from_name(p, ctx)));
            let clean = sanitize_segment(&raw);
            changed |= clean != raw;
            segments.push(clean);
        }
        Ok(Rendered {
            segments,
            changed,
            captured,
        })
    }

    /// Whether `folder` (segments relative to the destination) has the shape
    /// of this pattern. Every non-date part must equal its rendered value.
    /// With `ctx.date` set (a date read from the file name), date parts must
    /// equal their rendered values too; without it, they match any valid
    /// value of their kind. Names compare by [`folder_key`].
    pub fn matches_shape(&self, folder: &[String], ctx: &RenderCtx<'_>) -> bool {
        if folder.len() != self.segments.len() {
            return false;
        }
        self.segments
            .iter()
            .zip(folder)
            .all(|(segment, actual)| segment_matches(segment, actual, ctx))
    }
}

fn parse_segment(raw: &str, issues: &mut Vec<PatternIssue>) -> Option<Segment> {
    let before = issues.len();
    let mut parts = Vec::new();
    let mut lit = String::new();
    let mut chars = raw.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        match c {
            '{' if chars.peek().map(|&(_, n)| n) == Some('{') => {
                chars.next();
                lit.push('{');
            }
            '}' if chars.peek().map(|&(_, n)| n) == Some('}') => {
                chars.next();
                lit.push('}');
            }
            '}' => issues.push(PatternIssue::new(
                "syntax",
                format!("unmatched `}}` in `{raw}` (write `}}}}` for a literal brace)"),
            )),
            '{' => {
                let rest = &raw[i + 1..];
                let Some(end) = rest
                    .find(['}', '{'])
                    .filter(|&e| rest.as_bytes()[e] == b'}')
                else {
                    issues.push(PatternIssue::new(
                        "syntax",
                        format!("unclosed `{{` in `{raw}` (write `{{{{` for a literal brace)"),
                    ));
                    break;
                };
                let inner = &rest[..end];
                // Skip the placeholder body and its closing brace.
                for _ in 0..=inner.chars().count() {
                    chars.next();
                }
                if let Some(part) = parse_placeholder(inner, issues) {
                    if !lit.is_empty() {
                        parts.push(Part::Lit(std::mem::take(&mut lit)));
                    }
                    parts.push(part);
                }
            }
            other => lit.push(other),
        }
    }
    if !lit.is_empty() {
        parts.push(Part::Lit(lit));
    }
    (issues.len() == before).then_some(Segment { parts })
}

fn is_ident(text: &str) -> bool {
    let mut chars = text.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_lowercase() || c == '_')
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

fn parse_placeholder(inner: &str, issues: &mut Vec<PatternIssue>) -> Option<Part> {
    if inner.is_empty() {
        issues.push(PatternIssue::new("syntax", "empty placeholder `{}`"));
        return None;
    }
    let (name, spec) = match inner.split_once(':') {
        Some((name, spec)) => (name, Some(spec)),
        None => (inner, None),
    };
    let pad = match spec {
        None => None,
        Some(spec) => {
            let base = name.split('.').next().unwrap_or(name);
            let mut digits = spec.chars();
            let valid = DATE_KINDS.contains(&base)
                && digits.next() == Some('0')
                && matches!(digits.next(), Some('1'..='9'))
                && digits.next().is_none();
            if !valid && spec.starts_with(['d', 'a']) {
                issues.push(PatternIssue::new(
                    "syntax",
                    format!(
                        "`{{{inner}}}` is the match.name class form; in a path write zero-padding such as `{{{name}:02}}`"
                    ),
                ));
                return None;
            }
            if !valid {
                issues.push(PatternIssue::new(
                    "bad_format_spec",
                    format!(
                        "`{{{inner}}}`: the only format is zero-padding such as `:02`, on year, month or day"
                    ),
                ));
                return None;
            }
            spec[1..].parse::<usize>().ok()
        }
    };
    if let Some((head, key)) = name.split_once('.') {
        if head != "category" || !is_ident(key) {
            issues.push(PatternIssue::new(
                "unknown_placeholder",
                format!("unknown placeholder `{{{name}}}`"),
            ));
            return None;
        }
        return match Category::parse(key) {
            Some(c) => Some(Part::FixedCategory(c)),
            None => {
                issues.push(PatternIssue::new(
                    "unknown_category",
                    format!(
                        "unknown category `{key}` (known: {})",
                        Category::ALL.map(Category::as_str).join(", ")
                    ),
                ));
                None
            }
        };
    }
    if !is_ident(name) {
        issues.push(PatternIssue::new(
            "unknown_placeholder",
            format!("`{{{name}}}` is not a valid placeholder name (lowercase letters, digits, _)"),
        ));
        return None;
    }
    Some(match name {
        "year" => Part::Year(pad),
        "month" => Part::Month(pad),
        "day" => Part::Day(pad),
        "month_name" => Part::MonthName,
        "category" => Part::Category,
        "ext" => Part::Ext,
        "stem" => Part::Stem,
        var => Part::Var(var.to_owned()),
    })
}

fn padded(value: i64, pad: Pad) -> String {
    format!("{value:0width$}", width = pad.unwrap_or(0))
}

fn render_part(part: &Part, ctx: &RenderCtx<'_>, out: &mut String) -> Result<(), RenderError> {
    let date = || ctx.date.ok_or(RenderError::MissingDate);
    match part {
        Part::Lit(text) => out.push_str(text),
        Part::Year(pad) => out.push_str(&padded(i64::from(date()?.year()), *pad)),
        Part::Month(pad) => out.push_str(&padded(i64::from(date()?.month()), *pad)),
        Part::Day(pad) => out.push_str(&padded(i64::from(date()?.day()), *pad)),
        Part::MonthName => {
            let month = u8::try_from(date()?.month()).unwrap_or(0);
            out.push_str(ctx.lang.month_name(month).unwrap_or_default());
        }
        Part::Category => out.push_str(ctx.lang.category_name(ctx.category)),
        Part::FixedCategory(c) => out.push_str(ctx.lang.category_name(*c)),
        Part::Ext => out.push_str(ctx.ext.unwrap_or_default()),
        Part::Stem => out.push_str(ctx.stem.ok_or(RenderError::MissingName)?),
        Part::Var(name) => {
            let captured = ctx.captures.iter().find(|(n, _)| n == name).map(|(_, v)| v);
            out.push_str(
                captured
                    .or_else(|| ctx.vars.get(name))
                    .ok_or_else(|| RenderError::MissingVariable(name.clone()))?,
            );
        }
    }
    Ok(())
}

/// One piece of a date-bearing segment, ready for matching.
enum Token {
    /// Folded literal text.
    Lit(String),
    /// A number of this kind with optional padding.
    Num {
        min: i64,
        max: i64,
        digits: usize,
        pad: Pad,
    },
    /// Any month name in the language.
    MonthName,
}

/// Whether a part renders text taken from the file name.
fn from_name(part: &Part, ctx: &RenderCtx<'_>) -> bool {
    match part {
        Part::Stem | Part::Ext => true,
        Part::Var(name) => ctx.captures.iter().any(|(n, _)| n == name),
        _ => false,
    }
}

fn segment_matches(segment: &Segment, actual: &str, ctx: &RenderCtx<'_>) -> bool {
    let actual = folder_key(actual);
    if ctx.date.is_some() || !segment.parts.iter().any(Part::is_date) {
        let mut raw = String::new();
        for part in &segment.parts {
            if render_part(part, ctx, &mut raw).is_err() {
                return false;
            }
        }
        return folder_key(&sanitize_segment(&raw)) == actual;
    }
    let Some(mut tokens) = tokens_of(segment, ctx) else {
        return false;
    };
    // Sanitization trims a trailing literal's dots and spaces.
    if let Some(Token::Lit(last)) = tokens.last_mut() {
        let trimmed_len = last.trim_end_matches(['.', ' ']).len();
        last.truncate(trimmed_len);
    }
    match_tokens(&tokens, &actual, ctx.lang)
}

fn tokens_of(segment: &Segment, ctx: &RenderCtx<'_>) -> Option<Vec<Token>> {
    let mut tokens = Vec::new();
    let mut lit = String::new();
    let flush = |lit: &mut String, tokens: &mut Vec<Token>| {
        if !lit.is_empty() {
            let mapped: String = lit
                .chars()
                .map(|c| if is_forbidden_char(c) { '_' } else { c })
                .collect();
            tokens.push(Token::Lit(folder_key(&mapped)));
            lit.clear();
        }
    };
    for part in &segment.parts {
        let token = match part {
            Part::Year(pad) => Token::Num {
                min: 0,
                max: 9999,
                digits: 4,
                pad: *pad,
            },
            Part::Month(pad) => Token::Num {
                min: 1,
                max: 12,
                digits: 2,
                pad: *pad,
            },
            Part::Day(pad) => Token::Num {
                min: 1,
                max: 31,
                digits: 2,
                pad: *pad,
            },
            Part::MonthName => Token::MonthName,
            other => {
                render_part(other, ctx, &mut lit).ok()?;
                continue;
            }
        };
        flush(&mut lit, &mut tokens);
        tokens.push(token);
    }
    flush(&mut lit, &mut tokens);
    Some(tokens)
}

fn match_tokens(tokens: &[Token], text: &str, lang: FolderLanguage) -> bool {
    // Failed (token index, byte offset) pairs: each is tried once, so the
    // backtracking is O(tokens × text) instead of exponential.
    let mut failed = std::collections::HashSet::new();
    match_from(tokens, 0, text, 0, lang, &mut failed)
}

fn match_from(
    tokens: &[Token],
    ti: usize,
    text: &str,
    at: usize,
    lang: FolderLanguage,
    failed: &mut std::collections::HashSet<(usize, usize)>,
) -> bool {
    let Some(token) = tokens.get(ti) else {
        return at == text.len();
    };
    if failed.contains(&(ti, at)) {
        return false;
    }
    let rest = &text[at..];
    let matched = match token {
        Token::Lit(lit) => {
            rest.starts_with(lit.as_str())
                && match_from(tokens, ti + 1, text, at + lit.len(), lang, failed)
        }
        Token::MonthName => lang.month_names().iter().any(|name| {
            let key = folder_key(name);
            rest.starts_with(key.as_str())
                && match_from(tokens, ti + 1, text, at + key.len(), lang, failed)
        }),
        Token::Num {
            min,
            max,
            digits,
            pad,
        } => {
            let available = rest.bytes().take_while(u8::is_ascii_digit).count();
            let longest = available.min((*digits).max(pad.unwrap_or(0)));
            (1..=longest).any(|len| {
                let candidate = &rest[..len];
                let Ok(value) = candidate.parse::<i64>() else {
                    return false;
                };
                // Year is always 4 digits; the others render without padding
                // unless a pad is given. Exact re-rendering decides validity.
                let width = if *digits == 4 {
                    pad.unwrap_or(4).max(4)
                } else {
                    pad.unwrap_or(0)
                };
                (*min..=*max).contains(&value)
                    && format!("{value:0width$}") == candidate
                    && match_from(tokens, ti + 1, text, at + len, lang, failed)
            })
        }
    };
    if !matched {
        failed.insert((ti, at));
    }
    matched
}
