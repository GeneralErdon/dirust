#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::ffi::OsStr;

use dirust_core::classify::{Category, category_of, extension_lower};
use dirust_core::names::{FolderLanguage, folder_key, sanitize_segment};

fn cat(name: &str) -> Category {
    category_of(OsStr::new(name))
}

#[test]
fn extension_case_is_ignored() {
    assert_eq!(cat("IMG.JPG"), Category::Image);
    assert_eq!(cat("Doc.Pdf"), Category::Document);
    assert_eq!(
        extension_lower(OsStr::new("A.TaR.Gz")).as_deref(),
        Some("gz")
    );
    assert_eq!(cat("x.tar.gz"), Category::Archive);
}

#[test]
fn files_without_extension_are_other() {
    assert_eq!(cat("README"), Category::Other);
    assert_eq!(cat(".bashrc"), Category::Other);
    assert_eq!(cat("archive."), Category::Other);
}

#[test]
fn installers_and_categories_round_trip() {
    for ext in [
        "exe",
        "msi",
        "dmg",
        "pkg",
        "deb",
        "rpm",
        "appimage",
        "flatpakref",
        "apk",
    ] {
        assert_eq!(cat(&format!("x.{ext}")), Category::Installer, "{ext}");
    }
    for c in Category::ALL {
        assert_eq!(Category::parse(c.as_str()), Some(c));
    }
    assert_eq!(Category::parse("nope"), None);
}

#[test]
fn localized_names_match_spec() {
    use Category::*;
    use FolderLanguage::*;
    assert_eq!(Es.category_name(Image), "Imágenes");
    assert_eq!(Es.category_name(Video), "Vídeos");
    assert_eq!(Es.category_name(Archive), "Comprimidos");
    assert_eq!(En.category_name(Installer), "Installers");
    assert_eq!(En.month_name(3), Some("March"));
    assert_eq!(Es.month_name(3), Some("marzo"));
    assert_eq!(En.month_name(0), None);
    assert_eq!(Es.month_name(13), None);
    assert_eq!(FolderLanguage::parse("es"), Some(Es));
    assert_eq!(FolderLanguage::parse("fr"), None);
}

#[test]
fn folder_key_folds_case_and_normalization() {
    assert_eq!(folder_key("Ima\u{301}genes"), folder_key("imágenes"));
    assert_eq!(folder_key("IMAGES"), "images");
}

#[test]
fn sanitize_segment_spec_cases() {
    let cases = [
        ("", "_"),
        (".", "_"),
        ("..", "__"),
        ("a/b", "a_b"),
        ("a\\b", "a_b"),
        ("x:y*?", "x_y__"),
        ("name. . ", "name"),
        (" . ", "_"),
        ("CON", "CON_"),
        ("con.txt", "con_.txt"),
        ("COM1", "COM1_"),
        ("a\u{0}b", "a_b"),
        ("Ima\u{301}genes", "Imágenes"),
    ];
    for (raw, want) in cases {
        assert_eq!(sanitize_segment(raw), want, "input {raw:?}");
    }
    let long = "é".repeat(150);
    let out = sanitize_segment(&long);
    assert!(out.len() <= 255, "{} bytes", out.len());
    assert!(std::str::from_utf8(out.as_bytes()).is_ok());
    // Truncation that ends on a dot or space is re-trimmed.
    let dotted = format!("{}. x", "a".repeat(254));
    let out = sanitize_segment(&dotted);
    assert!(!out.ends_with('.') && !out.ends_with(' '), "{out:?}");
}

#[test]
fn windows_reserved_with_space_or_superscript() {
    assert_eq!(sanitize_segment("CON .x"), "CON _.x");
    assert_eq!(sanitize_segment("com¹"), "com¹_");
    assert_eq!(sanitize_segment("LPT³.txt"), "LPT³_.txt");
    assert_eq!(sanitize_segment("CONSOLE"), "CONSOLE");
}
