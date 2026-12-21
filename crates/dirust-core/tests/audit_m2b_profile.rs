#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Adversarial tests for the folder profile (M2b spec §5, §13.5, §13.7).

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use common::old_file;
use dirust_core::classify::Category;
use dirust_core::fsops::{FileSystem, RealFs};
use dirust_core::names::FolderLanguage;
use dirust_core::organize::date::DateSource;
use dirust_core::organize::report::SkipReason;
use dirust_core::organize::scan::ScannedFile;
use dirust_core::organize::{OrganizeRequest, organize_plan_with};
use dirust_core::paths::{AppDirs, ProtectedPaths};
use dirust_core::pins::Pins;
use dirust_core::profile::{
    ProfileRequest, group_shapes, group_shapes_counting, profile_folder_with,
};
use dirust_core::template::name_pattern::NamePattern;
use dirust_core::template::{parse_template, stem_chars};
use jiff::civil::{Date, date};

/// Deterministic names from pieces that stress the tokenizer.
fn names(seed: u64, count: usize, pieces: &[&str], max: u64) -> Vec<String> {
    let mut x = seed;
    let mut next = move |n: u64| {
        x = x
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (x >> 33) % n
    };
    let mut out: Vec<String> = (0..count)
        .map(|_| {
            let len = 1 + next(max);
            let stem: String = (0..len)
                .map(|_| pieces[usize::try_from(next(pieces.len() as u64)).unwrap()])
                .collect();
            format!("{stem}.jpg")
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

const HOSTILE: [&str; 24] = [
    "Foto",
    "foto",
    "FOTO",
    "İ",
    "ß",
    "ΟΔΟΣ",
    "οδος",
    "οδοσ",
    "é",
    "e\u{301}",
    "\u{301}",
    "\u{338}",
    "=",
    "{",
    "}",
    "#",
    "?",
    "*",
    "7",
    "2024",
    "1234567890",
    "_",
    " ",
    "٣",
];

/// §5.2 step 5, §13.7: the listed pattern matches every stem of its group
/// (seen here through the examples and through the group's file count).
#[test]
fn a_listed_pattern_misses_a_member() {
    for seed in 0..4 {
        let names = names(seed, 400, &HOSTILE, 5);
        let groups = group_shapes(names.iter().map(String::as_str));
        assert_eq!(groups.iter().map(|g| g.files).sum::<usize>(), names.len());
        for g in &groups {
            for text in [&g.pattern, &g.pattern_generic] {
                let text = text.as_deref().expect("short names fit the limits");
                let p = NamePattern::parse(text).unwrap();
                let hits = |n: &str| {
                    let stem = stem_chars(n.as_ref()).unwrap();
                    p.match_stem(&stem, i16::MAX).is_some()
                };
                for e in &g.examples {
                    assert!(hits(e), "{text} misses its example {e:?}");
                }
                let matched = names.iter().filter(|n| hits(n)).count();
                assert!(matched >= g.files, "{text}: {matched} < {}", g.files);
            }
        }
    }
}

/// §5.1: `--no-examples` uses the generic texts; they must hold no word.
#[test]
fn a_generic_shape_leaks_a_word() {
    let names = names(5, 800, &HOSTILE, 5);
    for g in group_shapes(names.iter().map(String::as_str)) {
        let pattern = g.pattern_generic.unwrap();
        for text in [g.shape_generic, pattern] {
            for word in ["Foto", "foto", "FOTO", "İ", "ß", "ΟΔ", "οδ", "é"] {
                assert!(!text.contains(word), "{word} in {text}");
            }
        }
    }
}

/// §5.2, §13.5: work per name is bounded even for a 10k-token stem.
#[test]
fn a_huge_stem_costs_more_than_its_cap() {
    let huge = "a1".repeat(5_000);
    let (groups, tokens) = group_shapes_counting([huge.as_str(), "b.jpg"].into_iter());
    assert!(tokens <= 129, "{tokens}");
    assert_eq!(groups.len(), 2);
    let long = groups.iter().find(|g| g.shape == "<long>").unwrap();
    assert_eq!((long.files, &long.pattern), (1, &None));
}

/// §5.2 step 6: value counts and `distinct` agree with a recount.
#[test]
fn word_value_counts_do_not_add_up() {
    let list = [
        "Ana 1.jpg",
        "ANA 2.jpg",
        "ana 3.jpg",
        "Bo 1.jpg",
        "bo 2.jpg",
        "Cy 1.jpg",
        "Di 1.jpg",
        "Ed 1.jpg",
        "Fa 1.jpg",
    ];
    let mut sorted = list;
    sorted.sort_unstable();
    let g = group_shapes(sorted.into_iter()).remove(0);
    let v = &g.values[0];
    assert_eq!((v.position, v.distinct), (0, 6));
    let top: Vec<(&str, usize)> = v.top.iter().map(|t| (t.value.as_str(), t.files)).collect();
    assert_eq!(
        top,
        [("ANA", 3), ("Bo", 2), ("Cy", 1), ("Di", 1), ("Ed", 1)]
    );
}

/// §5: `scan` and `organize` of one folder see the same files and leave the
/// same entries alone, with and without `-R`, hidden files and excludes.
#[test]
fn scan_and_organize_see_different_files() {
    let dir = tempfile::tempdir().unwrap();
    let base: PathBuf = RealFs.canonicalize(dir.path()).unwrap();
    let src = base.join("src");
    for f in [
        "a.txt",
        ".hidden.txt",
        "movie.mkv",
        "movie.mkv.part",
        "skip.log",
        "sub/b.txt",
        "sub/.c.txt",
        "sub/skip.log",
        "sub/deep/d.txt",
        "proj/Makefile",
        "proj/x.txt",
        "My.app/y.txt",
        ".cache/z.txt",
    ] {
        old_file(&src.join(f), f.as_bytes());
    }
    fs::write(src.join("fresh.txt"), b"now").unwrap();
    let protected = ProtectedPaths::new(
        &base.join("home"),
        &AppDirs {
            config_dir: base.join("cfg"),
            data_dir: base.join("data"),
        },
    );
    let dates = |_: &ScannedFile, _: Category| -> Option<(Date, DateSource)> {
        Some((date(2024, 1, 1), DateSource::Modified))
    };
    let now = SystemTime::now();
    for (recursive, include_hidden) in [(false, false), (true, false), (false, true), (true, true)]
    {
        let exclude = vec!["*.log".to_owned()];
        let min_age = Duration::from_secs(60);
        let profile = profile_folder_with(
            &ProfileRequest {
                source: src.clone(),
                recursive,
                include_hidden,
                exclude: exclude.clone(),
                min_age,
                protected: protected.clone(),
                pins: Pins::default(),
            },
            &RealFs,
            now,
            &dates,
        )
        .unwrap();
        let template = "name = \"t\"\n[[rules]]\nmatch = { glob = \"zzz\" }\npath = \"Z\"\n";
        let (_, report) = organize_plan_with(
            &OrganizeRequest {
                source: src.clone(),
                dest: src.clone(),
                template: parse_template(template).unwrap().0,
                template_label: "t".to_owned(),
                vars: BTreeMap::new(),
                recursive,
                include_hidden,
                exclude,
                min_age,
                lang: FolderLanguage::En,
                protected: protected.clone(),
                assignments: None,
                assignment_issues: vec![],
                pins: Pins::default(),
                include_hand_placed: false,
            },
            &RealFs,
            now,
            &dates,
        )
        .unwrap();
        let at = format!("-R {recursive}, hidden {include_hidden}");
        assert_eq!(profile.totals.files, report.leftovers.len(), "{at}");
        let mut skips: BTreeMap<SkipReason, usize> = BTreeMap::new();
        for s in &report.skipped {
            if !matches!(s.reason, SkipReason::NoRule | SkipReason::Directory) {
                *skips.entry(s.reason).or_default() += 1;
            }
        }
        assert_eq!(profile.skipped, skips, "{at}");
        assert_eq!(
            profile.shapes.iter().map(|s| s.files).sum::<usize>(),
            profile.totals.files
        );
    }
}
