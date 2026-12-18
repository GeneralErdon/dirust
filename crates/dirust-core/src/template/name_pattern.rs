//! `match.name` patterns: parsing, validation and the stem matcher (M2b spec §6).
//!
//! The matcher is a small dynamic program over (token, character) states with a
//! failure memo, so it runs in O(tokens × characters) per stem. It never uses
//! regular expressions.

use std::cell::RefCell;

use unicode_normalization::UnicodeNormalization;

use super::pattern::PatternIssue;

/// Most characters a pattern may have (after NFC).
pub const MAX_PATTERN_CHARS: usize = 256;
/// Most captures a pattern may have.
pub const MAX_CAPTURES: usize = 16;
/// Earliest year a `{year:d4}` capture accepts.
pub const MIN_YEAR: i16 = 1900;

/// Built-in path placeholders a capture must not shadow (`year`, `month`
/// and `day` are date captures instead).
const BUILTIN_NAMES: [&str; 4] = ["month_name", "category", "ext", "stem"];

/// What characters a capture accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Class {
    /// Any character.
    Any,
    /// ASCII digits.
    Digit,
    /// Unicode alphabetic characters and combining marks.
    Alpha,
}

impl Class {
    fn accepts(self, c: char) -> bool {
        match self {
            Class::Any => true,
            Class::Digit => c.is_ascii_digit(),
            Class::Alpha => c.is_alphabetic() || unicode_normalization::char::is_combining_mark(c),
        }
    }
}

/// A date field a capture sets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DateField {
    Year,
    Month,
    Day,
}

impl DateField {
    fn of(name: &str) -> Option<DateField> {
        match name {
            "year" => Some(DateField::Year),
            "month" => Some(DateField::Month),
            "day" => Some(DateField::Day),
            _ => None,
        }
    }
}

/// One element of the parsed pattern, before expansion.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Elem {
    Lit(char),
    AnyOne,
    Star,
    Capture {
        name: String,
        class: Class,
        /// `Some(n)` for `dN`; `None` for unbounded captures.
        width: Option<u8>,
    },
}

impl Elem {
    /// The class of an unbounded element, or `None` for a bounded one.
    fn unbounded(&self) -> Option<Class> {
        match self {
            Elem::Star => Some(Class::Any),
            Elem::Capture {
                class, width: None, ..
            } => Some(*class),
            _ => None,
        }
    }
}

/// One token of the expanded matching program.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tok {
    /// A literal character, already folded.
    Lit(char),
    /// Exactly one character of a class.
    One(Class),
    /// Zero or more characters of a class (`*`, the tail of an unbounded capture).
    Many(Class),
    /// Start of capture `i`.
    Open(u8),
    /// End of capture `i`.
    Close(u8),
}

/// A capture's metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CaptureInfo {
    name: String,
    date: Option<DateField>,
    /// Fixed width, for `dN` captures.
    width: Option<u8>,
}

/// A parsed, valid `match.name` pattern.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamePattern {
    toks: Vec<Tok>,
    caps: Vec<CaptureInfo>,
    match_all: bool,
}

/// Which date fields a pattern captures.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DateCaptures {
    /// `{year:d4}` is captured.
    pub year: bool,
    /// `{month:dN}` is captured.
    pub month: bool,
    /// `{day:dN}` is captured.
    pub day: bool,
}

/// What a successful match captured.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Captures<'p> {
    /// Every non-date capture as (name, NFC text), in pattern order.
    pub values: Vec<(&'p str, String)>,
    /// The date from the date captures (month and day default to 1), or
    /// `None` when `year` is not captured.
    pub date: Option<jiff::civil::Date>,
}

/// The 1:1 case fold (spec §6.6): the lowercase if it is one character,
/// otherwise the character itself.
pub fn fold(c: char) -> char {
    let mut lower = c.to_lowercase();
    match (lower.next(), lower.next()) {
        (Some(l), None) => l,
        _ => c,
    }
}

/// The NFC characters of `s`, as the matcher takes them.
pub fn nfc_chars(s: &str) -> Vec<char> {
    s.nfc().collect()
}

fn issue(code: &'static str, message: impl Into<String>) -> PatternIssue {
    PatternIssue::new(code, message)
}

fn valid_capture_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// Parse the `:class` part of a capture.
fn parse_class(name: &str, spec: &str) -> Result<(Class, Option<u8>), PatternIssue> {
    match spec {
        "d" => return Ok((Class::Digit, None)),
        "a" => return Ok((Class::Alpha, None)),
        _ => {}
    }
    if let Some(n) = spec.strip_prefix('d')
        && n.len() == 1
        && let Some(w) = n.chars().next().and_then(|c| c.to_digit(10))
        && (1..=9).contains(&w)
    {
        // `w` is 1..=9, so it fits in u8.
        return Ok((Class::Digit, Some(w as u8)));
    }
    if !spec.is_empty() && spec.chars().all(|c| c.is_ascii_digit()) {
        let n = spec.trim_start_matches('0');
        let n = if n.is_empty() { "1" } else { n };
        return Err(issue(
            "invalid_name_pattern",
            format!(
                "`{{{name}:{spec}}}` is the path padding form; in match.name write `{{{name}:d{n}}}` for exactly {n} digit(s)"
            ),
        ));
    }
    Err(issue(
        "invalid_name_pattern",
        format!("unknown class `{spec}` in `{{{name}:{spec}}}`; use d, d1..d9 or a"),
    ))
}

/// Split the pattern text into elements; reports syntax problems.
fn lex(text: &str) -> Result<Vec<Elem>, PatternIssue> {
    let chars: Vec<char> = text.chars().collect();
    let mut elems = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '{' if chars.get(i + 1) == Some(&'{') => {
                elems.push(Elem::Lit('{'));
                i += 2;
            }
            '}' if chars.get(i + 1) == Some(&'}') => {
                elems.push(Elem::Lit('}'));
                i += 2;
            }
            '}' => {
                return Err(issue(
                    "invalid_name_pattern",
                    "unbalanced `}`; write `}}` for a literal brace",
                ));
            }
            '{' => {
                let Some(len) = chars[i + 1..].iter().position(|&c| c == '}') else {
                    return Err(issue(
                        "invalid_name_pattern",
                        "unbalanced `{`; write `{{` for a literal brace",
                    ));
                };
                let inner: String = chars[i + 1..i + 1 + len].iter().collect();
                let (name, spec) = match inner.split_once(':') {
                    Some((n, s)) => (n, Some(s)),
                    None => (inner.as_str(), None),
                };
                if !valid_capture_name(name) {
                    return Err(issue(
                        "invalid_name_pattern",
                        format!(
                            "invalid capture name `{name}`; use lowercase letters, digits and _, starting with a letter"
                        ),
                    ));
                }
                let (class, width) = match spec {
                    None => (Class::Any, None),
                    Some(s) => parse_class(name, s)?,
                };
                elems.push(Elem::Capture {
                    name: name.to_owned(),
                    class,
                    width,
                });
                i += len + 2;
            }
            '*' => {
                if elems.last() != Some(&Elem::Star) {
                    elems.push(Elem::Star);
                }
                i += 1;
            }
            '?' => {
                elems.push(Elem::AnyOne);
                i += 1;
            }
            c => {
                elems.push(Elem::Lit(c));
                i += 1;
            }
        }
    }
    Ok(elems)
}

/// Semantic checks on the element list; every problem is collected.
fn check(elems: &[Elem]) -> Vec<PatternIssue> {
    let mut issues = Vec::new();
    let captures: Vec<(&str, Class, Option<u8>)> = elems
        .iter()
        .filter_map(|e| match e {
            Elem::Capture { name, class, width } => Some((name.as_str(), *class, *width)),
            _ => None,
        })
        .collect();
    if captures.len() > MAX_CAPTURES {
        issues.push(issue(
            "invalid_name_pattern",
            format!(
                "the pattern has {} captures; at most {MAX_CAPTURES} are allowed",
                captures.len()
            ),
        ));
    }
    for pair in elems.windows(2) {
        if let (Some(a), Some(b)) = (pair[0].unbounded(), pair[1].unbounded()) {
            let disjoint = matches!(
                (a, b),
                (Class::Digit, Class::Alpha) | (Class::Alpha, Class::Digit)
            ) && pair[0] != Elem::Star
                && pair[1] != Elem::Star;
            if !disjoint {
                issues.push(issue(
                    "ambiguous_split",
                    "two open-ended parts (`*`, `{x}`, `{x:d}`, `{x:a}`) are next to each other; put a literal or a fixed-width capture between them",
                ));
            }
        }
    }
    let mut seen: Vec<&str> = Vec::new();
    let mut dates = DateCaptures::default();
    for &(name, class, width) in &captures {
        if seen.contains(&name) {
            issues.push(issue(
                "duplicate_capture",
                format!("the capture `{name}` appears twice"),
            ));
        }
        seen.push(name);
        if BUILTIN_NAMES.contains(&name) || name.starts_with("category.") {
            issues.push(issue(
                "capture_shadows_placeholder",
                format!("`{name}` is a built-in placeholder; pick another capture name"),
            ));
        }
        match DateField::of(name) {
            Some(DateField::Year) => {
                dates.year = true;
                if (class, width) != (Class::Digit, Some(4)) {
                    issues.push(issue(
                        "year_not_4_digits",
                        "a year capture must be `{year:d4}`",
                    ));
                }
            }
            Some(field) => {
                if field == DateField::Month {
                    dates.month = true;
                } else {
                    dates.day = true;
                }
                if class != Class::Digit || !matches!(width, Some(1 | 2)) {
                    issues.push(issue(
                        "date_capture_not_digits",
                        format!("a {name} capture must be `{{{name}:d2}}` or `{{{name}:d1}}`"),
                    ));
                }
            }
            None => {}
        }
    }
    if dates.month && !dates.year {
        issues.push(issue(
            "date_capture_incomplete",
            "a month capture needs a `{year:d4}` capture too",
        ));
    }
    if dates.day && !dates.month {
        issues.push(issue(
            "date_capture_incomplete",
            "a day capture needs a month capture too",
        ));
    }
    issues
}

impl NamePattern {
    /// Parse and validate a `match.name` pattern. All problems are reported.
    pub fn parse(text: &str) -> Result<NamePattern, Vec<PatternIssue>> {
        let text: String = text.nfc().collect();
        let len = text.chars().count();
        if len == 0 {
            return Err(vec![issue("invalid_name_pattern", "the pattern is empty")]);
        }
        if len > MAX_PATTERN_CHARS {
            return Err(vec![issue(
                "invalid_name_pattern",
                format!(
                    "the pattern has {len} characters; at most {MAX_PATTERN_CHARS} are allowed"
                ),
            )]);
        }
        let elems = lex(&text).map_err(|i| vec![i])?;
        let issues = check(&elems);
        if !issues.is_empty() {
            return Err(issues);
        }
        Ok(Self::expand(&elems))
    }

    fn expand(elems: &[Elem]) -> NamePattern {
        let mut toks = Vec::new();
        let mut caps = Vec::new();
        for e in elems {
            match e {
                Elem::Lit(c) => toks.push(Tok::Lit(fold(*c))),
                Elem::AnyOne => toks.push(Tok::One(Class::Any)),
                Elem::Star => toks.push(Tok::Many(Class::Any)),
                Elem::Capture { name, class, width } => {
                    // At most MAX_CAPTURES (16) captures pass validation.
                    let i = caps.len() as u8;
                    toks.push(Tok::Open(i));
                    match width {
                        Some(n) => {
                            toks.extend(std::iter::repeat_n(Tok::One(*class), usize::from(*n)))
                        }
                        None => {
                            toks.push(Tok::One(*class));
                            toks.push(Tok::Many(*class));
                        }
                    }
                    toks.push(Tok::Close(i));
                    caps.push(CaptureInfo {
                        name: name.clone(),
                        date: DateField::of(name),
                        width: *width,
                    });
                }
            }
        }
        NamePattern {
            match_all: elems == [Elem::Star],
            toks,
            caps,
        }
    }

    /// Capture names, in pattern order.
    pub fn capture_names(&self) -> impl Iterator<Item = &str> {
        self.caps.iter().map(|c| c.name.as_str())
    }

    /// Which date fields the pattern captures.
    pub fn date_captures(&self) -> DateCaptures {
        let mut d = DateCaptures::default();
        for c in &self.caps {
            match c.date {
                Some(DateField::Year) => d.year = true,
                Some(DateField::Month) => d.month = true,
                Some(DateField::Day) => d.day = true,
                None => {}
            }
        }
        d
    }

    /// Whether the pattern is exactly `*`.
    pub fn is_match_all(&self) -> bool {
        self.match_all
    }

    /// Match an NFC stem (see [`nfc_chars`]). Years above `max_year` are
    /// rejected.
    pub fn match_stem(&self, stem: &[char], max_year: i16) -> Option<Captures<'_>> {
        self.match_stem_counting(stem, max_year).0
    }

    /// [`NamePattern::match_stem`], also returning how many states were
    /// evaluated (for linearity tests).
    #[doc(hidden)]
    pub fn match_stem_counting(
        &self,
        stem: &[char],
        max_year: i16,
    ) -> (Option<Captures<'_>>, usize) {
        let width = stem.len() + 1;
        let bits = (self.toks.len() + 1) * width;
        MEMO.with(|memo| {
            let mut memo = memo.borrow_mut();
            let words = bits.div_ceil(64);
            if memo.len() < words {
                memo.resize(words, 0);
            }
            memo[..words].fill(0);
            let mut run = Run {
                toks: &self.toks,
                caps: &self.caps,
                stem,
                max_year,
                memo: &mut memo[..words],
                width,
                spans: vec![(0, 0); self.caps.len()],
                visits: 0,
            };
            let ok = run.go(0, 0);
            let visits = run.visits;
            let caps = if ok {
                self.captures(stem, &run.spans)
            } else {
                None
            };
            (caps, visits)
        })
    }

    fn captures(&self, stem: &[char], spans: &[(usize, usize)]) -> Option<Captures<'_>> {
        let mut out = Captures::default();
        let (mut year, mut month, mut day) = (None, 1, 1);
        for (info, &(start, end)) in self.caps.iter().zip(spans) {
            let text = &stem[start..end];
            match info.date {
                Some(field) => {
                    let v = digits_value(text);
                    match field {
                        DateField::Year => year = Some(v),
                        DateField::Month => month = v,
                        DateField::Day => day = v,
                    }
                }
                None => out.values.push((info.name.as_str(), text.iter().collect())),
            }
        }
        if let Some(y) = year {
            let y = i16::try_from(y).ok()?;
            let m = i8::try_from(month).ok()?;
            let d = i8::try_from(day).ok()?;
            out.date = Some(jiff::civil::Date::new(y, m, d).ok()?);
        }
        Some(out)
    }
}

/// Value of a run of at most 9 ASCII digits.
fn digits_value(text: &[char]) -> u32 {
    text.iter()
        .filter_map(|c| c.to_digit(10))
        .fold(0, |acc, d| acc * 10 + d)
}

thread_local! {
    /// Failure memo, reused between calls on the same thread.
    static MEMO: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
}

struct Run<'a> {
    toks: &'a [Tok],
    caps: &'a [CaptureInfo],
    stem: &'a [char],
    max_year: i16,
    memo: &'a mut [u64],
    width: usize,
    spans: Vec<(usize, usize)>,
    visits: usize,
}

impl Run<'_> {
    fn failed(&self, ti: usize, pos: usize) -> bool {
        let bit = ti * self.width + pos;
        self.memo[bit / 64] & (1 << (bit % 64)) != 0
    }

    fn mark_failed(&mut self, ti: usize, pos: usize) {
        let bit = ti * self.width + pos;
        self.memo[bit / 64] |= 1 << (bit % 64);
    }

    /// Whether tokens `ti..` match `stem[pos..]` exactly. Open-ended tokens
    /// try "stop here" before "take one more", so the shortest split wins.
    fn go(&mut self, ti: usize, pos: usize) -> bool {
        if self.failed(ti, pos) {
            return false;
        }
        self.visits += 1;
        let ok = match self.toks.get(ti) {
            None => pos == self.stem.len(),
            Some(&tok) => self.step(tok, ti, pos),
        };
        if !ok {
            self.mark_failed(ti, pos);
        }
        ok
    }

    fn step(&mut self, tok: Tok, ti: usize, pos: usize) -> bool {
        let next = self.stem.get(pos).copied();
        match tok {
            Tok::Lit(c) => next.is_some_and(|s| fold(s) == c) && self.go(ti + 1, pos + 1),
            Tok::One(class) => next.is_some_and(|s| class.accepts(s)) && self.go(ti + 1, pos + 1),
            Tok::Many(class) => {
                self.go(ti + 1, pos)
                    || (next.is_some_and(|s| class.accepts(s)) && self.go(ti, pos + 1))
            }
            Tok::Open(i) => {
                let ok = self.go(ti + 1, pos);
                if ok {
                    self.spans[usize::from(i)].0 = pos;
                }
                ok
            }
            Tok::Close(i) => {
                let ok = self.date_in_range(usize::from(i), pos) && self.go(ti + 1, pos);
                if ok {
                    self.spans[usize::from(i)].1 = pos;
                }
                ok
            }
        }
    }

    /// Range check of a fixed-width date capture ending at `end`.
    fn date_in_range(&self, i: usize, end: usize) -> bool {
        let info = &self.caps[i];
        let (Some(field), Some(w)) = (info.date, info.width) else {
            return true;
        };
        let start = end - usize::from(w);
        let v = digits_value(&self.stem[start..end]);
        match field {
            DateField::Year => (u32::from(MIN_YEAR.unsigned_abs())
                ..=u32::try_from(self.max_year).unwrap_or(0))
                .contains(&v),
            DateField::Month => (1..=12).contains(&v),
            DateField::Day => (1..=31).contains(&v),
        }
    }
}
