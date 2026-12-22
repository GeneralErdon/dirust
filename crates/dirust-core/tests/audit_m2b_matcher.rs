#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Adversarial tests for `match.name` (M2b spec §6, §13.1, §13.3): the matcher
//! against a brute-force reference, linearity, folding and date ranges.

use dirust_core::template::name_pattern::{NamePattern, nfc_chars};
use unicode_reference::fold;

const MAX_YEAR: i16 = 2027;

/// Small deterministic generator (LCG): failures reproduce.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        usize::try_from((self.0 >> 33) % n as u64).unwrap()
    }

    fn pick<T: Copy>(&mut self, items: &[T]) -> T {
        items[self.below(items.len())]
    }
}

/// The §6.6 fold, written again from the spec text.
mod unicode_reference {
    pub fn fold(c: char) -> char {
        let lower: Vec<char> = c.to_lowercase().collect();
        if lower.len() == 1 { lower[0] } else { c }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Class {
    Any,
    Digit,
    Alpha,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum El {
    Lit(char),
    One,
    Star,
    Cap(String, Class, Option<usize>),
}

fn accepts(class: Class, c: char) -> bool {
    match class {
        Class::Any => true,
        Class::Digit => c.is_ascii_digit(),
        // No combining marks are generated outside NFC-composed letters.
        Class::Alpha => c.is_alphabetic(),
    }
}

fn text_of(els: &[El]) -> String {
    els.iter()
        .map(|e| match e {
            El::Lit('{') => "{{".to_owned(),
            El::Lit('}') => "}}".to_owned(),
            El::Lit(c) => c.to_string(),
            El::One => "?".to_owned(),
            El::Star => "*".to_owned(),
            El::Cap(n, Class::Any, _) => format!("{{{n}}}"),
            El::Cap(n, Class::Alpha, _) => format!("{{{n}:a}}"),
            El::Cap(n, Class::Digit, None) => format!("{{{n}:d}}"),
            El::Cap(n, Class::Digit, Some(w)) => format!("{{{n}:d{w}}}"),
        })
        .collect()
}

fn field_ok(name: &str, text: &[char]) -> bool {
    let value = || {
        text.iter()
            .collect::<String>()
            .parse::<u32>()
            .expect("digits")
    };
    match name {
        "year" => (1900..=u32::try_from(MAX_YEAR).unwrap()).contains(&value()),
        "month" => (1..=12).contains(&value()),
        "day" => (1..=31).contains(&value()),
        _ => true,
    }
}

/// §6.2 word for word: each open part tries every length, shortest first.
fn reference(els: &[El], stem: &[char]) -> Option<Vec<(String, String)>> {
    let Some((first, rest)) = els.split_first() else {
        return stem.is_empty().then(Vec::new);
    };
    match first {
        El::Lit(c) => {
            let (s, tail) = stem.split_first()?;
            (fold(*s) == fold(*c)).then(|| reference(rest, tail))?
        }
        El::One => reference(rest, stem.split_first()?.1),
        El::Star => (0..=stem.len()).find_map(|n| reference(rest, &stem[n..])),
        El::Cap(name, class, width) => {
            let lengths = match width {
                Some(w) => *w..=*w,
                None => 1..=stem.len(),
            };
            lengths.filter(|n| *n <= stem.len()).find_map(|n| {
                let (text, tail) = stem.split_at(n);
                if !text.iter().all(|c| accepts(*class, *c)) || !field_ok(name, text) {
                    return None;
                }
                let mut found = reference(rest, tail)?;
                found.insert(0, (name.clone(), text.iter().collect()));
                Some(found)
            })
        }
    }
}

fn open_class(e: &El) -> Option<Class> {
    match e {
        El::Star => Some(Class::Any),
        El::Cap(_, c, None) => Some(*c),
        _ => None,
    }
}

/// §6.2: open neighbours of overlapping classes are errors.
fn ambiguous(els: &[El]) -> bool {
    els.windows(2)
        .any(|w| match (open_class(&w[0]), open_class(&w[1])) {
            (Some(a), Some(b)) => a == b || a == Class::Any || b == Class::Any,
            _ => false,
        })
}

fn values(p: &NamePattern, stem: &[char]) -> Option<Vec<(String, String)>> {
    p.match_stem(stem, MAX_YEAR).map(|c| {
        c.values
            .into_iter()
            .map(|(n, v)| (n.to_owned(), v))
            .collect()
    })
}

/// §6.2, §6.6, §13.1.
#[test]
fn matcher_disagrees_with_brute_force_shortest_leftmost() {
    let mut rng = Rng(7);
    let letters = [
        'a', 'A', 'b', '1', '2', '-', 'é', 'É', 'İ', 'i', 'ß', 'Σ', 'ς', '{',
    ];
    let (mut matched, mut rejected) = (0, 0);
    for _ in 0..60_000 {
        let mut els: Vec<El> = Vec::new();
        for k in 0..=rng.below(6) {
            let e = match rng.below(8) {
                0..=2 => El::Lit(rng.pick(&letters)),
                3 => El::One,
                4 => El::Star,
                5 => El::Cap(format!("c{k}"), Class::Any, None),
                6 => El::Cap(format!("c{k}"), Class::Alpha, None),
                _ => El::Cap(
                    format!("c{k}"),
                    Class::Digit,
                    rng.pick(&[None, Some(1), Some(2)]),
                ),
            };
            if !(e == El::Star && els.last() == Some(&El::Star)) {
                els.push(e);
            }
        }
        let text = text_of(&els);
        let parsed = NamePattern::parse(&text);
        assert_eq!(parsed.is_err(), ambiguous(&els), "{text}: {parsed:?}");
        let Ok(pattern) = parsed else {
            rejected += 1;
            continue;
        };
        for _ in 0..4 {
            let stem: Vec<char> = (0..rng.below(9)).map(|_| rng.pick(&letters)).collect();
            let expected = reference(&els, &stem);
            matched += usize::from(expected.is_some());
            assert_eq!(values(&pattern, &stem), expected, "{text} on {stem:?}");
        }
    }
    assert!(matched > 5_000 && rejected > 1_000, "{matched} {rejected}");
}

/// §6.3: ranges are checked as each capture closes, with backtracking; the
/// day-of-month check comes after, without backtracking.
#[test]
fn date_ranges_disagree_with_brute_force() {
    let mut rng = Rng(99);
    let cap = |n: &str, w| El::Cap(n.to_owned(), Class::Digit, Some(w));
    let mut dated = 0;
    for _ in 0..40_000 {
        let mut els = Vec::new();
        let filler = |rng: &mut Rng| match rng.below(4) {
            0 => Some(El::Star),
            1 => Some(El::One),
            2 => Some(El::Lit('_')),
            _ => None,
        };
        els.extend(filler(&mut rng));
        let mut dates = vec![cap("year", 4), cap("month", 1 + rng.below(2))];
        if rng.below(2) == 0 {
            dates.push(cap("day", 1 + rng.below(2)));
        }
        if rng.below(2) == 0 {
            dates.reverse();
        }
        for d in dates {
            els.push(d);
            els.extend(filler(&mut rng));
        }
        let pattern = NamePattern::parse(&text_of(&els)).unwrap();
        // Digits that often make plausible years, months and days.
        let mut stem = String::new();
        for _ in 0..1 + rng.below(5) {
            stem.push_str(rng.pick(&["20", "19", "02", "30", "1", "0", "_", "29", "00", "24"]));
        }
        let stem: Vec<char> = stem.chars().collect();
        let expected = reference(&els, &stem).and_then(|caps| {
            let get = |name: &str| {
                caps.iter()
                    .find(|(n, _)| n == name)
                    .map_or(1, |(_, v)| v.parse::<i16>().unwrap())
            };
            jiff::civil::Date::new(
                get("year"),
                i8::try_from(get("month")).unwrap(),
                i8::try_from(get("day")).unwrap(),
            )
            .ok()
        });
        dated += usize::from(expected.is_some());
        let got = pattern.match_stem(&stem, MAX_YEAR).and_then(|c| c.date);
        assert_eq!(got, expected, "{} on {stem:?}", text_of(&els));
    }
    assert!(dated > 200, "{dated}");
}

/// §6.5: the failure memo is reused between calls; nothing may leak from a
/// big pattern into a small one or back.
#[test]
fn stale_memo_changes_a_later_match() {
    let big = NamePattern::parse(&"*a?".repeat(80)).unwrap();
    let small = NamePattern::parse("{x}_{y:d2}").unwrap();
    let long: Vec<char> = "a".repeat(200).chars().collect();
    let stem = nfc_chars("a_b_12");
    let fresh = small.match_stem(&stem, MAX_YEAR);
    assert!(fresh.is_some());
    for _ in 0..50 {
        let _ = big.match_stem(&long, MAX_YEAR);
        assert_eq!(small.match_stem(&stem, MAX_YEAR), fresh);
    }
}

/// §6.5, §13.1: at most one visit per (token, position) state, for every
/// hostile pattern, on 255-character stems (composed letters included).
#[test]
fn hostile_patterns_visit_a_state_twice() {
    let patterns = [
        "*?".repeat(128),
        "*a".repeat(128),
        (0..16)
            .map(|i| format!("{{c{i}}}a"))
            .collect::<Vec<_>>()
            .concat(),
        format!("*{{year:d4}}*{{month:d2}}*{{day:d2}}{}", "*1".repeat(100)),
        (0..8)
            .map(|i| format!("{{l{i}:a}}{{n{i}:d}}"))
            .collect::<Vec<_>>()
            .concat(),
    ];
    let stems = [
        "a".repeat(255),
        "é".repeat(255),
        "1".repeat(254) + "b",
        "a1".repeat(127) + "-",
        "x\u{0323}\u{0301}".repeat(85),
    ];
    for text in &patterns {
        let p = NamePattern::parse(text).unwrap();
        for stem in &stems {
            let chars = nfc_chars(stem);
            let (_, visits) = p.match_stem_counting(&chars, MAX_YEAR);
            // Tokens: a pattern has at most 256 characters; open captures
            // expand to 4 tokens, date captures to at most 6.
            let states = (256 + 16 * 6 + 1) * (chars.len() + 1);
            assert!(visits <= states, "{text}: {visits} > {states}");
        }
    }
}

/// The matcher recurses; the longest pattern on the longest name must fit the
/// 1 MiB main-thread stack of Windows.
#[test]
fn deepest_match_overflows_a_small_stack() {
    let ok = std::thread::Builder::new()
        .stack_size(1 << 20)
        .spawn(|| {
            let p = NamePattern::parse(&format!("{}a{{x}}", "?*".repeat(125))).unwrap();
            p.match_stem(&nfc_chars(&"a".repeat(255)), MAX_YEAR)
                .is_some()
        })
        .unwrap()
        .join()
        .unwrap();
    assert!(ok);
}

/// §6.1, §6.6, §13.1: counts are in characters of the NFC stem, and letters
/// whose lowercase is two characters keep their count.
#[test]
fn multi_character_lowercase_shifts_a_fixed_width() {
    let p = NamePattern::parse("İ?_{y:d2}").unwrap();
    assert!(p.match_stem(&nfc_chars("İx_12"), MAX_YEAR).is_some());
    assert!(
        p.match_stem(&nfc_chars("I\u{0307}x_12"), MAX_YEAR)
            .is_some()
    );
    assert!(p.match_stem(&nfc_chars("İ_12"), MAX_YEAR).is_none());
    let any = NamePattern::parse("{w:a}-{n:d}").unwrap();
    let caps = any
        .match_stem(&nfc_chars("cafe\u{0301}-7"), MAX_YEAR)
        .unwrap();
    assert_eq!(caps.values[0].1, "café");
}

/// §6.3, §13.3: century leap rules and values with zeros.
#[test]
fn leap_years_and_zero_fields_are_accepted_wrongly() {
    let p = NamePattern::parse("{year:d4}-{month:d2}-{day:d2}").unwrap();
    let date = |s: &str| p.match_stem(&nfc_chars(s), MAX_YEAR).and_then(|c| c.date);
    for bad in [
        "1900-02-29",
        "2023-02-29",
        "2024-02-30",
        "2024-04-31",
        "0000-01-01",
        "1899-12-31",
        "2024-00-10",
        "2024-01-00",
        "2024-13-01",
        "2028-01-01",
    ] {
        assert_eq!(date(bad), None, "{bad}");
    }
    for good in ["2000-02-29", "2024-02-29", "1900-01-01", "2027-12-31"] {
        assert_eq!(date(good).unwrap().to_string(), good);
    }
}
