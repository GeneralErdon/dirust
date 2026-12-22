//! Name shapes (M2b spec §5.2): group file stems by their token structure,
//! so an agent can write `match.name` patterns without seeing every name.

use std::cmp::Reverse;
use std::collections::HashMap;
use std::path::Path;

use serde::Serialize;
use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

use crate::classify::extension_lower;
use crate::template::name_pattern::{NamePattern, fold};

/// Stems with more tokens than this share one `<long>` group.
pub const MAX_SHAPE_TOKENS: usize = 128;
/// Example names kept per shape.
pub const SHAPE_EXAMPLES: usize = 3;
/// Word positions whose values are listed.
pub const VALUE_POSITIONS: usize = 4;
/// Values listed per position.
pub const TOP_VALUES: usize = 5;
/// Display of the long-names group.
pub const LONG_SHAPE: &str = "<long>";

/// One token of a stem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Tok<'s> {
    /// A run of ASCII digits, by length.
    Digits(usize),
    /// A run of letters (with the combining marks inside it).
    Word(&'s str),
    /// Any other character.
    Lit(char),
}

/// Grouping key: words are all alike.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum KeyTok {
    Digits(usize),
    Word,
    Lit(char),
}

/// Split an NFC stem into tokens; `None` past [`MAX_SHAPE_TOKENS`].
pub(crate) fn tokenize(stem: &str) -> Option<Vec<Tok<'_>>> {
    let mut toks = Vec::new();
    let mut chars = stem.char_indices().peekable();
    while let Some((start, c)) = chars.next() {
        if toks.len() == MAX_SHAPE_TOKENS {
            return None;
        }
        if c.is_ascii_digit() {
            let mut len = 1;
            while chars.next_if(|(_, n)| n.is_ascii_digit()).is_some() {
                len += 1;
            }
            toks.push(Tok::Digits(len));
        } else if c.is_alphabetic() {
            let mut end = start + c.len_utf8();
            while let Some((i, n)) =
                chars.next_if(|(_, n)| n.is_alphabetic() || is_combining_mark(*n))
            {
                end = i + n.len_utf8();
            }
            toks.push(Tok::Word(&stem[start..end]));
        } else {
            toks.push(Tok::Lit(c));
        }
    }
    Some(toks)
}

fn words_fold_equal(a: &str, b: &str) -> bool {
    a.chars().count() == b.chars().count() && a.chars().map(fold).eq(b.chars().map(fold))
}

fn fold_key(word: &str) -> String {
    word.chars().map(fold).collect()
}

/// An extension and how many files have it.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct ExtCount {
    /// Lowercase extension; `""` for none.
    pub ext: String,
    /// Files.
    pub files: usize,
}

/// One value at a word position.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct ValueCount {
    /// The word, spelled as the first file in sorted order has it.
    pub value: String,
    /// Files with this word (compared case-insensitively).
    pub files: usize,
}

/// The values a varying word position takes.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct WordValues {
    /// Word position, counted from 0 over the word tokens (`{wK}`).
    pub position: usize,
    /// Distinct values.
    pub distinct: usize,
    /// The most common values, most files first, then by folded value.
    pub top: Vec<ValueCount>,
}

/// Files sharing one name shape.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct ShapeGroup {
    /// Display: `#` per digit, shared words as written, `{word}` otherwise;
    /// literal `{`, `}` and `#` doubled.
    pub shape: String,
    /// A `match.name` pattern matching every stem in the group, when it fits
    /// the pattern limits.
    pub pattern: Option<String>,
    /// Like `shape` with every word as `{word}` (no names leak).
    pub shape_generic: String,
    /// Like `pattern` with every word as `{wK:a}`.
    pub pattern_generic: Option<String>,
    /// Files in the group.
    pub files: usize,
    /// Extensions, most files first, then by name.
    pub extensions: Vec<ExtCount>,
    /// Values of the varying words among the first positions.
    pub values: Vec<WordValues>,
    /// The first names in sorted order.
    pub examples: Vec<String>,
}

/// Per word position: the shared spelling (until a member differs) and,
/// for the first positions, the value counts.
#[derive(Default)]
struct Position {
    /// `Some` while every member has a fold-equal word.
    shared: Option<String>,
    differs: bool,
    /// folded → (first spelling, files, first index for order).
    values: HashMap<String, (String, usize)>,
}

struct Acc {
    files: usize,
    exts: HashMap<String, usize>,
    examples: Vec<String>,
    positions: Vec<Position>,
    /// The first member's tokens, kept owned for display.
    first: Vec<OwnedTok>,
}

#[derive(Clone)]
enum OwnedTok {
    Digits(usize),
    Word,
    Lit(char),
}

impl Acc {
    fn new(toks: &[Tok<'_>]) -> Acc {
        Acc {
            files: 0,
            exts: HashMap::new(),
            examples: Vec::new(),
            positions: Vec::new(),
            first: toks
                .iter()
                .map(|t| match t {
                    Tok::Digits(n) => OwnedTok::Digits(*n),
                    Tok::Word(_) => OwnedTok::Word,
                    Tok::Lit(c) => OwnedTok::Lit(*c),
                })
                .collect(),
        }
    }

    fn add(&mut self, name: &str, ext: String, words: &[&str]) {
        self.files += 1;
        *self.exts.entry(ext).or_default() += 1;
        let at = self.examples.partition_point(|e| e.as_str() < name);
        if at < SHAPE_EXAMPLES {
            self.examples.insert(at, name.to_owned());
            self.examples.truncate(SHAPE_EXAMPLES);
        }
        if self.positions.len() < words.len() {
            self.positions.resize_with(words.len(), Position::default);
        }
        for (k, (word, pos)) in words.iter().zip(&mut self.positions).enumerate() {
            match &pos.shared {
                None if !pos.differs => pos.shared = Some((*word).to_owned()),
                Some(s) if !words_fold_equal(s, word) => {
                    pos.shared = None;
                    pos.differs = true;
                }
                _ => {}
            }
            if k < VALUE_POSITIONS {
                pos.values
                    .entry(fold_key(word))
                    .and_modify(|v| v.1 += 1)
                    .or_insert_with(|| ((*word).to_owned(), 1));
            }
        }
    }

    fn finish(self, long: bool) -> ShapeGroup {
        let mut extensions: Vec<ExtCount> = self
            .exts
            .into_iter()
            .map(|(ext, files)| ExtCount { ext, files })
            .collect();
        extensions.sort_by(|a, b| b.files.cmp(&a.files).then_with(|| a.ext.cmp(&b.ext)));
        if long {
            return ShapeGroup {
                shape: LONG_SHAPE.to_owned(),
                pattern: None,
                shape_generic: LONG_SHAPE.to_owned(),
                pattern_generic: None,
                files: self.files,
                extensions,
                values: Vec::new(),
                examples: self.examples,
            };
        }
        let shared: Vec<Option<&str>> = self
            .positions
            .iter()
            .map(|p| (!p.differs).then_some(p.shared.as_deref()).flatten())
            .collect();
        let (shape, pattern) = render(&self.first, &shared);
        let generic = vec![None; shared.len()];
        let (shape_generic, pattern_generic) = render(&self.first, &generic);
        let values = self
            .positions
            .iter()
            .enumerate()
            .take(VALUE_POSITIONS)
            .filter(|(_, p)| p.differs)
            .map(|(position, p)| {
                let mut top: Vec<(&String, &(String, usize))> = p.values.iter().collect();
                top.sort_by(|a, b| b.1.1.cmp(&a.1.1).then_with(|| a.0.cmp(b.0)));
                WordValues {
                    position,
                    distinct: top.len(),
                    top: top
                        .into_iter()
                        .take(TOP_VALUES)
                        .map(|(_, (value, files))| ValueCount {
                            value: value.clone(),
                            files: *files,
                        })
                        .collect(),
                }
            })
            .collect();
        ShapeGroup {
            shape,
            pattern,
            shape_generic,
            pattern_generic,
            files: self.files,
            extensions,
            values,
            examples: self.examples,
        }
    }
}

/// Display and pattern for a token sequence; `shared[k]` is the literal
/// spelling of word position `k`, or `None` when it varies.
fn render(toks: &[OwnedTok], shared: &[Option<&str>]) -> (String, Option<String>) {
    let mut shape = String::new();
    let mut pattern = String::new();
    let (mut word, mut digits) = (0usize, 0usize);
    for tok in toks {
        match tok {
            OwnedTok::Digits(n) => {
                shape.extend(std::iter::repeat_n('#', *n));
                if *n <= 9 {
                    pattern.push_str(&format!("{{n{digits}:d{n}}}"));
                } else {
                    pattern.push_str(&format!("{{n{digits}:d}}"));
                }
                digits += 1;
            }
            OwnedTok::Word => {
                match shared.get(word).copied().flatten() {
                    Some(text) => {
                        shape.push_str(text);
                        pattern.push_str(text);
                    }
                    None => {
                        shape.push_str("{word}");
                        pattern.push_str(&format!("{{w{word}:a}}"));
                    }
                }
                word += 1;
            }
            OwnedTok::Lit(c) => {
                match c {
                    '{' => shape.push_str("{{"),
                    '}' => shape.push_str("}}"),
                    '#' => shape.push_str("##"),
                    c => shape.push(*c),
                }
                match c {
                    '{' => pattern.push_str("{{"),
                    '}' => pattern.push_str("}}"),
                    '*' | '?' => pattern.push('?'),
                    c => pattern.push(*c),
                }
            }
        }
    }
    let valid = NamePattern::parse(&pattern).is_ok();
    (shape, valid.then_some(pattern))
}

/// Group file names by shape. Groups are sorted by file count, most first,
/// then by shape key. Linear in the total length of the names.
#[doc(hidden)]
pub fn group_shapes<'a>(names: impl Iterator<Item = &'a str>) -> Vec<ShapeGroup> {
    group_shapes_counting(names).0
}

/// [`group_shapes`], also returning how many tokens were produced (for
/// linearity tests).
#[doc(hidden)]
pub fn group_shapes_counting<'a>(names: impl Iterator<Item = &'a str>) -> (Vec<ShapeGroup>, usize) {
    let mut groups: HashMap<Vec<KeyTok>, Acc> = HashMap::new();
    let mut long: Option<Acc> = None;
    let mut tokens = 0usize;
    for name in names {
        let path = Path::new(name);
        let stem: String = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(name)
            .nfc()
            .collect();
        let ext = extension_lower(path.as_os_str()).unwrap_or_default();
        match tokenize(&stem) {
            None => {
                tokens += MAX_SHAPE_TOKENS;
                long.get_or_insert_with(|| Acc::new(&[]))
                    .add(name, ext, &[]);
            }
            Some(toks) => {
                tokens += toks.len();
                let key: Vec<KeyTok> = toks
                    .iter()
                    .map(|t| match t {
                        Tok::Digits(n) => KeyTok::Digits(*n),
                        Tok::Word(_) => KeyTok::Word,
                        Tok::Lit(c) => KeyTok::Lit(*c),
                    })
                    .collect();
                let words: Vec<&str> = toks
                    .iter()
                    .filter_map(|t| match t {
                        Tok::Word(w) => Some(*w),
                        _ => None,
                    })
                    .collect();
                groups
                    .entry(key)
                    .or_insert_with(|| Acc::new(&toks))
                    .add(name, ext, &words);
            }
        }
    }
    let mut keyed: Vec<(Option<Vec<KeyTok>>, ShapeGroup)> = groups
        .into_iter()
        .map(|(key, acc)| (Some(key), acc.finish(false)))
        .collect();
    if let Some(acc) = long {
        keyed.push((None, acc.finish(true)));
    }
    keyed.sort_by(|a, b| {
        Reverse(a.1.files)
            .cmp(&Reverse(b.1.files))
            .then_with(|| a.0.cmp(&b.0))
    });
    (keyed.into_iter().map(|(_, g)| g).collect(), tokens)
}
