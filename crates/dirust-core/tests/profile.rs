#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use common::old_file;
use dirust_core::classify::Category;
use dirust_core::fsops::{FileSystem, RealFs};
use dirust_core::organize::OrganizeError;
use dirust_core::organize::date::DateSource;
use dirust_core::organize::scan::ScannedFile;
use dirust_core::paths::{AppDirs, ProtectedPaths};
use dirust_core::pins::Pins;
use dirust_core::profile::{
    FolderProfile, ProfileRequest, group_shapes, group_shapes_counting, profile_folder_with,
};
use dirust_core::template::name_pattern::{NamePattern, nfc_chars};
use jiff::civil::{Date, date};

struct T {
    _dir: tempfile::TempDir,
    base: PathBuf,
    src: PathBuf,
}

fn world() -> T {
    let dir = tempfile::tempdir().unwrap();
    let base = RealFs.canonicalize(dir.path()).unwrap();
    let src = base.join("src");
    fs::create_dir(&src).unwrap();
    T {
        _dir: dir,
        base,
        src,
    }
}

fn req(t: &T) -> ProfileRequest {
    ProfileRequest {
        source: t.src.clone(),
        recursive: false,
        include_hidden: false,
        exclude: vec![],
        min_age: Duration::from_secs(60),
        protected: ProtectedPaths::new(
            &t.base.join("home"),
            &AppDirs {
                config_dir: t.base.join("cfg"),
                data_dir: t.base.join("data"),
            },
        ),
        pins: Pins::default(),
    }
}

/// Year from the first 4 characters of the name, when they are digits.
fn by_name(file: &ScannedFile, _: Category) -> Option<(Date, DateSource)> {
    let name = file.path.file_name()?.to_str()?;
    let year: i16 = name.get(..4)?.parse().ok()?;
    Some((date(year, 1, 1), DateSource::Modified))
}

fn profile(r: &ProfileRequest) -> FolderProfile {
    profile_folder_with(r, &RealFs, SystemTime::now(), &by_name).unwrap()
}

fn stem_of(name: &str) -> &str {
    name.rsplit_once('.').map_or(name, |(s, _)| s)
}

fn assert_pattern_matches(pattern: &str, names: &[&str]) {
    let p = NamePattern::parse(pattern).unwrap_or_else(|e| panic!("{pattern}: {e:?}"));
    for name in names {
        assert!(
            p.match_stem(&nfc_chars(stem_of(name)), i16::MAX).is_some(),
            "{pattern} vs {name}"
        );
    }
}

#[test]
fn categories_always_eight() {
    let t = world();
    old_file(&t.src.join("a.jpg"), b"xyz");
    let p = profile(&req(&t));
    assert_eq!(p.categories.len(), 8);
    let order: Vec<Category> = p.categories.iter().map(|c| c.category).collect();
    assert_eq!(order, Category::ALL);
    let image = p
        .categories
        .iter()
        .find(|c| c.category == Category::Image)
        .unwrap();
    assert_eq!((image.files, image.bytes), (1, 3));
    assert_eq!(p.totals.files, 1);
    assert_eq!(p.totals.bytes, 3);
}

#[test]
fn img_shape_shows_shared_word() {
    let t = world();
    for n in 1..=3 {
        old_file(&t.src.join(format!("IMG_000{n}.jpg")), b"x");
    }
    let p = profile(&req(&t));
    assert_eq!(p.shapes.len(), 1);
    let s = &p.shapes[0];
    assert_eq!(s.shape, "IMG_####");
    assert_eq!(s.pattern.as_deref(), Some("IMG_{n0:d4}"));
    assert_eq!(s.shape_generic, "{word}_####");
    assert_eq!(s.pattern_generic.as_deref(), Some("{w0:a}_{n0:d4}"));
    assert_eq!(s.files, 3);
    assert_eq!(s.examples, ["IMG_0001.jpg", "IMG_0002.jpg", "IMG_0003.jpg"]);
    assert_eq!(s.extensions[0].ext, "jpg");
    assert!(s.values.is_empty());
}

#[test]
fn varying_words_get_values() {
    let t = world();
    old_file(&t.src.join("2023-05-12 Wedding.jpg"), b"1");
    old_file(&t.src.join("2023-05-13 Wedding.jpg"), b"2");
    old_file(&t.src.join("2023-06-01 Beach.jpg"), b"3");
    let p = profile(&req(&t));
    let s = &p.shapes[0];
    assert_eq!(s.shape, "####-##-## {word}");
    assert_eq!(s.pattern.as_deref(), Some("{n0:d4}-{n1:d2}-{n2:d2} {w0:a}"));
    assert_eq!(s.values.len(), 1);
    assert_eq!(s.values[0].position, 0);
    assert_eq!(s.values[0].distinct, 2);
    assert_eq!(s.values[0].top[0].value, "Wedding");
    assert_eq!(s.values[0].top[0].files, 2);
    assert_eq!(s.values[0].top[1].value, "Beach");
}

#[test]
fn generated_pattern_matches_every_member() {
    let mut names: Vec<String> = Vec::new();
    let words = ["Wedding", "beach", "Café", "Ανα", "ΟΔΟΣ", "x", "Größe"];
    for i in 0..200 {
        let w = words[i % words.len()];
        let name = match i % 5 {
            0 => format!("IMG_{i:04}.jpg"),
            1 => format!("2023-{:02}-{:02} {w}.jpg", i % 12 + 1, i % 28 + 1),
            2 => format!("{w} {w} ({i}).pdf"),
            3 => format!("scan{i}_{w}#{{x}}.png"),
            _ => format!("{w}-{i}-{w}.txt"),
        };
        names.push(name);
    }
    names.sort();
    let groups = group_shapes(names.iter().map(String::as_str));
    assert!(groups.len() > 3);
    for g in &groups {
        let members: Vec<&str> = names
            .iter()
            .map(String::as_str)
            .filter(|n| g.examples.contains(&(*n).to_owned()))
            .collect();
        let pattern = g.pattern.as_deref().unwrap();
        assert_pattern_matches(pattern, &members);
        assert_pattern_matches(g.pattern_generic.as_deref().unwrap(), &members);
    }
    // Every name, not only the examples, matches its group's pattern.
    for name in &names {
        let hit = groups.iter().any(|g| {
            let p = NamePattern::parse(g.pattern.as_deref().unwrap()).unwrap();
            p.match_stem(&nfc_chars(stem_of(name)), i16::MAX).is_some()
        });
        assert!(hit, "{name}");
    }
}

#[test]
fn literal_braces_and_hash_are_escaped() {
    let groups = group_shapes(["a{b}#1.txt"].into_iter());
    assert_eq!(groups[0].shape, "a{{b}}###");
    assert_eq!(groups[0].pattern.as_deref(), Some("a{{b}}#{n0:d1}"));
    assert_pattern_matches("a{{b}}#{n0:d1}", &["a{b}#1.txt"]);
}

#[test]
fn star_and_question_mark_become_question_marks() {
    let groups = group_shapes(["a*b?.txt"].into_iter());
    assert_eq!(groups[0].pattern.as_deref(), Some("a?b?"));
}

#[test]
fn long_digit_run_is_open_digits() {
    let groups = group_shapes(["1234567890123.jpg"].into_iter());
    assert_eq!(groups[0].pattern.as_deref(), Some("{n0:d}"));
}

#[test]
fn long_stem_goes_to_long_group() {
    let name = format!("{}.txt", "a-".repeat(70));
    let groups = group_shapes([name.as_str()].into_iter());
    assert_eq!(groups[0].shape, "<long>");
    assert!(groups[0].pattern.is_none());
    assert_eq!(groups[0].files, 1);
}

#[test]
fn too_many_varying_runs_has_no_pattern() {
    let a: Vec<String> = (0..20).map(|i| i.to_string()).collect();
    let b: Vec<String> = (0..20).map(|i| (i + 1).to_string()).collect();
    let (a, b) = (
        format!("{}.txt", a.join("_")),
        format!("{}.txt", b.join("_")),
    );
    let groups = group_shapes([a.as_str(), b.as_str()].into_iter());
    assert!(groups.iter().all(|g| g.pattern.is_none()), "{groups:?}");
}

#[test]
fn final_sigma_word_is_not_shared_unless_fold_equal() {
    let names = ["ΟΔΟΣ_1.txt", "οδος_2.txt"];
    let groups = group_shapes(names.into_iter());
    assert_eq!(groups.len(), 1);
    assert_pattern_matches(groups[0].pattern.as_deref().unwrap(), &names);
}

#[test]
fn protected_root_is_refused() {
    let t = world();
    let data = t.base.join("data");
    fs::create_dir(&data).unwrap();
    let mut r = req(&t);
    r.source = data;
    assert!(matches!(
        profile_folder_with(&r, &RealFs, SystemTime::now(), &by_name),
        Err(OrganizeError::ProtectedRoot(_))
    ));
}

#[test]
fn project_root_is_refused() {
    let t = world();
    fs::create_dir(t.src.join(".git")).unwrap();
    assert!(matches!(
        profile_folder_with(&req(&t), &RealFs, SystemTime::now(), &by_name),
        Err(OrganizeError::RootIsProject { .. })
    ));
}

#[cfg(target_os = "linux")]
#[test]
fn non_utf8_counted() {
    use std::os::unix::ffi::OsStrExt;
    let t = world();
    old_file(
        &t.src.join(std::ffi::OsStr::from_bytes(b"caf\xe9.jpg")),
        b"x",
    );
    old_file(&t.src.join("ok.jpg"), b"x");
    let p = profile(&req(&t));
    assert_eq!(p.non_utf8_names, 1);
    assert_eq!(p.totals.files, 2);
    assert_eq!(p.shapes.iter().map(|s| s.files).sum::<usize>(), 1);
}

#[test]
fn subfolders_counted_and_opaque_null() {
    let t = world();
    old_file(&t.src.join("Old/a.jpg"), b"x");
    old_file(&t.src.join("Old/b.jpg"), b"x");
    fs::create_dir_all(t.src.join("proj/.git")).unwrap();
    fs::create_dir_all(t.src.join("Empty")).unwrap();
    let p = profile(&req(&t));
    let subs: Vec<(&str, Option<usize>, bool)> = p
        .subfolders
        .iter()
        .map(|s| (s.path.as_str(), s.files, s.opaque))
        .collect();
    assert_eq!(
        subs,
        [
            ("Old", Some(2), false),
            ("Empty", Some(0), false),
            ("proj", None, true)
        ]
    );
    assert_eq!(p.totals.subfolders, 3);
    assert!(
        !p.skipped
            .contains_key(&dirust_core::organize::report::SkipReason::Directory)
    );

    let mut r = req(&t);
    r.recursive = true;
    old_file(&t.src.join("Old/deep/c.jpg"), b"x");
    let p = profile(&r);
    let old = p.subfolders.iter().find(|s| s.path == "Old").unwrap();
    assert_eq!(old.files, Some(3));
    let proj = p.subfolders.iter().find(|s| s.path == "proj").unwrap();
    assert_eq!((proj.files, proj.opaque), (None, true));
}

#[test]
fn years_and_sources() {
    let t = world();
    old_file(&t.src.join("2020 a.jpg"), b"x");
    old_file(&t.src.join("2024 b.jpg"), b"x");
    old_file(&t.src.join("2024 c.jpg"), b"x");
    old_file(&t.src.join("nodate.jpg"), b"x");
    let p = profile(&req(&t));
    let years: Vec<(i16, usize)> = p.years.iter().map(|y| (y.year, y.files)).collect();
    assert_eq!(years, [(2024, 2), (2020, 1)]);
    assert_eq!(p.no_date, 1);
    assert_eq!(p.date_sources, BTreeMap::from([(DateSource::Modified, 3)]));
}

#[test]
fn extensions_sorted_by_count_then_name() {
    let t = world();
    for name in ["a.png", "b.jpg", "c.jpg", "d", "e.PNG"] {
        old_file(&t.src.join(name), b"x");
    }
    let p = profile(&req(&t));
    let ext: Vec<(&str, usize)> = p
        .extensions
        .iter()
        .map(|e| (e.ext.as_str(), e.files))
        .collect();
    assert_eq!(ext, [("jpg", 2), ("png", 2), ("", 1)]);
}

#[test]
fn hand_placed_counted() {
    let t = world();
    let file = t.src.join("a.jpg");
    old_file(&file, b"x");
    old_file(&t.src.join("b.jpg"), b"x");
    let mut r = req(&t);
    r.pins.insert(file.clone(), RealFs.entry(&file).unwrap().1);
    let p = profile(&r);
    assert_eq!(p.totals.hand_placed, 1);
    assert_eq!(p.totals.files, 2);
}

#[test]
fn group_shapes_handles_50k_in_memory() {
    // Deterministic pseudo-random 12-character names.
    let mut seed: u64 = 0x2545_F491_4F6C_DD1D;
    let alphabet: Vec<char> = "abcXYZ019_- .éß".chars().collect();
    let names: Vec<String> = (0..50_000)
        .map(|_| {
            (0..12)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    alphabet[usize::try_from(seed % alphabet.len() as u64).unwrap()]
                })
                .collect::<String>()
                + ".txt"
        })
        .collect();
    let (groups, tokens) = group_shapes_counting(names.iter().map(String::as_str));
    assert!(groups.len() <= 50_000);
    assert!(tokens <= 50_000 * 13, "{tokens}");
    assert_eq!(groups.iter().map(|g| g.files).sum::<usize>(), 50_000);
}

#[test]
fn subfolder_counts_use_the_same_filters_with_and_without_recursion() {
    let t = world();
    old_file(&t.src.join("Old/a.log"), b"x");
    old_file(&t.src.join("Old/b.jpg"), b"x");
    fs::write(t.src.join("Old/fresh.jpg"), b"x").unwrap();
    let mut r = req(&t);
    r.exclude = vec!["*.log".to_owned()];
    assert_eq!(profile(&r).subfolders[0].files, Some(1));
    r.recursive = true;
    assert_eq!(profile(&r).subfolders[0].files, Some(1));
}
