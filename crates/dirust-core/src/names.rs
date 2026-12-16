//! Folder names: localization, comparison keys and sanitization.

use std::ffi::OsStr;

use serde::{Deserialize, Serialize};
use unicode_normalization::UnicodeNormalization;

use crate::classify::Category;

/// Language of the folder and month names that templates render.
///
/// Separate from the UI language: changing messages must never rename folders.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum FolderLanguage {
    /// English.
    En,
    /// Spanish (Spain).
    Es,
}

const MONTHS_EN: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

const MONTHS_ES: [&str; 12] = [
    "enero",
    "febrero",
    "marzo",
    "abril",
    "mayo",
    "junio",
    "julio",
    "agosto",
    "septiembre",
    "octubre",
    "noviembre",
    "diciembre",
];

impl FolderLanguage {
    /// `en` or `es`.
    pub fn parse(text: &str) -> Option<FolderLanguage> {
        match text {
            "en" => Some(FolderLanguage::En),
            "es" => Some(FolderLanguage::Es),
            _ => None,
        }
    }

    /// `en` or `es`.
    pub fn as_str(self) -> &'static str {
        match self {
            FolderLanguage::En => "en",
            FolderLanguage::Es => "es",
        }
    }

    /// Localized folder name of a category (spec §6.7).
    pub fn category_name(self, category: Category) -> &'static str {
        use Category::*;
        match (self, category) {
            (FolderLanguage::En, Document) => "Documents",
            (FolderLanguage::En, Image) => "Images",
            (FolderLanguage::En, Video) => "Videos",
            (FolderLanguage::En, Audio) => "Audio",
            (FolderLanguage::En, Archive) => "Archives",
            (FolderLanguage::En, Installer) => "Installers",
            (FolderLanguage::En, Code) => "Code",
            (FolderLanguage::En, Other) => "Other",
            (FolderLanguage::Es, Document) => "Documentos",
            (FolderLanguage::Es, Image) => "Imágenes",
            (FolderLanguage::Es, Video) => "Vídeos",
            (FolderLanguage::Es, Audio) => "Audio",
            (FolderLanguage::Es, Archive) => "Comprimidos",
            (FolderLanguage::Es, Installer) => "Instaladores",
            (FolderLanguage::Es, Code) => "Código",
            (FolderLanguage::Es, Other) => "Otros",
        }
    }

    /// Month name for 1–12.
    pub fn month_name(self, month: u8) -> Option<&'static str> {
        let index = usize::from(month).checked_sub(1)?;
        self.month_names().get(index).copied()
    }

    /// All twelve month names, January first.
    pub fn month_names(self) -> &'static [&'static str; 12] {
        match self {
            FolderLanguage::En => &MONTHS_EN,
            FolderLanguage::Es => &MONTHS_ES,
        }
    }
}

/// Comparison key for names: NFC, then lowercase. Used for every name
/// comparison (collisions, spelling reuse, shape matching).
pub fn folder_key(name: &str) -> String {
    name.nfc().collect::<String>().to_lowercase()
}

/// [`folder_key`] of an OS string (lossy for non-UTF-8 names).
pub fn folder_key_os(name: &OsStr) -> String {
    folder_key(&name.to_string_lossy())
}

/// Device names Windows refuses as file or folder names.
pub const RESERVED_WINDOWS: [&str; 28] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9", "COM¹", "COM²",
    "COM³", "LPT¹", "LPT²", "LPT³",
];

/// Maximum bytes of one rendered folder segment.
const MAX_SEGMENT_BYTES: usize = 255;

/// Whether `c` may not appear in a folder name on some supported OS.
pub fn is_forbidden_char(c: char) -> bool {
    c.is_control() || matches!(c, '/' | '\\' | '<' | '>' | ':' | '"' | '|' | '?' | '*')
}

/// Whether the part before the first dot is a Windows reserved name.
pub fn is_reserved_windows(name: &str) -> bool {
    // Windows ignores spaces before the extension: `CON .x` is `CON`.
    let base = name.split('.').next().unwrap_or(name).trim_end_matches(' ');
    RESERVED_WINDOWS
        .iter()
        .any(|r| r.eq_ignore_ascii_case(base))
}

/// Make a rendered value safe as one folder segment (spec §6.5).
pub fn sanitize_segment(raw: &str) -> String {
    let mapped: String = raw
        .nfc()
        .map(|c| if is_forbidden_char(c) { '_' } else { c })
        .collect();
    // `.` and `..` are mapped before trimming, or trimming would erase them.
    let mut out = match mapped.as_str() {
        "." | ".." => fix_empty_and_dots(&mapped),
        _ => fix_empty_and_dots(trim_trailing(&mapped)),
    };
    if is_reserved_windows(&out) {
        let at = out.find('.').unwrap_or(out.len());
        out.insert(at, '_');
    }
    if out.len() > MAX_SEGMENT_BYTES {
        let mut cut = MAX_SEGMENT_BYTES;
        while !out.is_char_boundary(cut) {
            cut -= 1;
        }
        out.truncate(cut);
        out = fix_empty_and_dots(trim_trailing(&out));
    }
    out
}

fn trim_trailing(text: &str) -> &str {
    text.trim_end_matches(['.', ' '])
}

fn fix_empty_and_dots(text: &str) -> String {
    match text {
        "" | "." => "_".to_owned(),
        ".." => "__".to_owned(),
        other => other.to_owned(),
    }
}
