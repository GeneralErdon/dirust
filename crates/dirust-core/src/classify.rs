//! File categories from the extension (no content sniffing).

use std::ffi::OsStr;
use std::path::Path;

use serde::{Deserialize, Serialize};

/// Coarse kind of a file, decided by its last extension.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    /// Text, office documents, e-books.
    Document,
    /// Photos and pictures.
    Image,
    /// Movies and clips.
    Video,
    /// Music and recordings.
    Audio,
    /// Compressed archives and disk images.
    Archive,
    /// Installers and packages.
    Installer,
    /// Source code and structured text.
    Code,
    /// Everything else.
    Other,
}

impl Category {
    /// Every category, in display order.
    pub const ALL: [Category; 8] = [
        Category::Document,
        Category::Image,
        Category::Video,
        Category::Audio,
        Category::Archive,
        Category::Installer,
        Category::Code,
        Category::Other,
    ];

    /// Stable snake_case key, as used in templates and JSON.
    pub fn as_str(self) -> &'static str {
        match self {
            Category::Document => "document",
            Category::Image => "image",
            Category::Video => "video",
            Category::Audio => "audio",
            Category::Archive => "archive",
            Category::Installer => "installer",
            Category::Code => "code",
            Category::Other => "other",
        }
    }

    /// Inverse of [`Category::as_str`].
    pub fn parse(key: &str) -> Option<Category> {
        Category::ALL.into_iter().find(|c| c.as_str() == key)
    }
}

const TABLE: &[(Category, &[&str])] = &[
    (
        Category::Image,
        &[
            "jpg", "jpeg", "png", "gif", "webp", "heic", "heif", "tif", "tiff", "bmp", "svg",
            "raw", "cr2", "nef", "arw", "dng",
        ],
    ),
    (
        Category::Video,
        &["mp4", "mov", "m4v", "mkv", "avi", "webm", "3gp", "wmv"],
    ),
    (
        Category::Audio,
        &["mp3", "flac", "wav", "ogg", "m4a", "aac", "opus", "wma"],
    ),
    (
        Category::Archive,
        &[
            "zip", "rar", "7z", "tar", "gz", "tgz", "bz2", "xz", "zst", "iso",
        ],
    ),
    (
        Category::Installer,
        &[
            "exe",
            "msi",
            "dmg",
            "pkg",
            "deb",
            "rpm",
            "appimage",
            "flatpakref",
            "apk",
        ],
    ),
    (
        Category::Code,
        &[
            "rs", "py", "js", "ts", "jsx", "tsx", "java", "c", "h", "cpp", "hpp", "go", "rb",
            "php", "sh", "ps1", "json", "yaml", "yml", "toml", "sql", "html", "css",
        ],
    ),
    (
        Category::Document,
        &[
            "pdf", "doc", "docx", "odt", "rtf", "txt", "md", "xls", "xlsx", "ods", "csv", "ppt",
            "pptx", "odp", "epub",
        ],
    ),
];

/// The last extension of `name`, lowercased, when it exists and is UTF-8.
///
/// `.bashrc` has no extension; `archive.` has an empty one, reported as `None`.
pub fn extension_lower(name: &OsStr) -> Option<String> {
    Path::new(name)
        .extension()
        .and_then(OsStr::to_str)
        .filter(|ext| !ext.is_empty())
        .map(str::to_ascii_lowercase)
}

/// Category of a file name, keyed on its last extension.
pub fn category_of(name: &OsStr) -> Category {
    let Some(ext) = extension_lower(name) else {
        return Category::Other;
    };
    TABLE
        .iter()
        .find(|(_, exts)| exts.contains(&ext.as_str()))
        .map_or(Category::Other, |(category, _)| *category)
}
