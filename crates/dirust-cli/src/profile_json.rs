//! `dirust scan` output: the capped JSON (M2b spec §5.1) and the human
//! report (§5.3), both built from the engine's full `FolderProfile`.

use std::borrow::Cow;
use std::ffi::OsStr;
use std::fmt::Write as _;

use dirust_core::classify::{Category, category_of};
use dirust_core::pathcodec::path_to_json;
use dirust_core::profile::{ExtCount, FolderProfile, ShapeGroup};
use serde_json::{Value, json};

use crate::output::{human_bytes, one_line};

/// Most extensions listed.
const MAX_EXTENSIONS: usize = 20;
/// Most years listed; older ones are summed.
const MAX_YEARS: usize = 30;
/// Most name shapes listed.
const MAX_SHAPES: usize = 30;
/// Most extensions listed per shape.
const MAX_SHAPE_EXTENSIONS: usize = 5;
/// Most subfolders listed.
const MAX_SUBFOLDERS: usize = 50;
/// Longest string taken from a name, in characters.
const MAX_STRING_CHARS: usize = 64;
/// Largest serialized `data`, in bytes.
const MAX_DATA_BYTES: usize = 16 * 1024;
/// Rows of the human tables.
const HUMAN_ROWS: usize = 10;

/// `s` cut to [`MAX_STRING_CHARS`] characters; `…` marks the cut.
fn cut(s: &str) -> Cow<'_, str> {
    if s.chars().nth(MAX_STRING_CHARS).is_none() {
        return Cow::Borrowed(s);
    }
    let mut short: String = s.chars().take(MAX_STRING_CHARS - 1).collect();
    short.push('…');
    Cow::Owned(short)
}

fn extensions_json(extensions: &[ExtCount], max: usize) -> Vec<Value> {
    extensions
        .iter()
        .take(max)
        .map(|e| json!({ "ext": cut(&e.ext), "files": e.files }))
        .collect()
}

/// The extensions to show. Without examples, only the well-known ones: the
/// rest may be a piece of a name (`Dr. Juana`), so they are counted as `*`.
fn shown_extensions(extensions: &[ExtCount], no_examples: bool) -> Cow<'_, [ExtCount]> {
    let known = |e: &&ExtCount| {
        e.ext.is_empty() || category_of(OsStr::new(&format!("x.{}", e.ext))) != Category::Other
    };
    if !no_examples || extensions.iter().all(|e| known(&e)) {
        return Cow::Borrowed(extensions);
    }
    let mut shown: Vec<ExtCount> = extensions.iter().filter(known).cloned().collect();
    let files = extensions
        .iter()
        .filter(|e| !known(e))
        .map(|e| e.files)
        .sum();
    let at = shown.partition_point(|e| e.files >= files);
    shown.insert(
        at,
        ExtCount {
            ext: "*".to_owned(),
            files,
        },
    );
    Cow::Owned(shown)
}

/// The year rows: at most [`MAX_YEARS`], newest first, then `older`.
fn years(p: &FolderProfile) -> Vec<(String, usize)> {
    let mut rows: Vec<(String, usize)> = p
        .years
        .iter()
        .take(MAX_YEARS)
        .map(|y| (y.year.to_string(), y.files))
        .collect();
    let older: usize = p.years.iter().skip(MAX_YEARS).map(|y| y.files).sum();
    if older > 0 {
        rows.push(("older".to_owned(), older));
    }
    rows
}

/// The display and pattern to show for a shape.
fn shape_texts(s: &ShapeGroup, no_examples: bool) -> (&str, Option<&str>) {
    if no_examples {
        (&s.shape_generic, s.pattern_generic.as_deref())
    } else {
        (&s.shape, s.pattern.as_deref())
    }
}

fn shape_json(s: &ShapeGroup, no_examples: bool) -> Value {
    let (shape, pattern) = shape_texts(s, no_examples);
    let mut v = json!({
        "shape": shape,
        "pattern": pattern,
        "files": s.files,
        "extensions": extensions_json(
            &shown_extensions(&s.extensions, no_examples),
            MAX_SHAPE_EXTENSIONS,
        ),
    });
    if no_examples {
        return v;
    }
    v["examples"] = s.examples.iter().map(|e| cut(e)).collect();
    if !s.values.is_empty() {
        v["values"] = s
            .values
            .iter()
            .map(|w| {
                let top: Vec<Value> = w
                    .top
                    .iter()
                    .map(|t| json!({ "value": cut(&t.value), "files": t.files }))
                    .collect();
                json!({ "position": w.position, "distinct": w.distinct, "top": top })
            })
            .collect();
    }
    v
}

/// The lists the byte budget can shorten.
struct Lists {
    shapes: Vec<Value>,
    subfolders: Vec<Value>,
    extensions: Vec<Value>,
}

impl Lists {
    /// Remove the least useful remaining piece: examples, values, then
    /// extensions of the last shape that has them, then whole shapes,
    /// subfolders and extensions. `false` when nothing is left.
    fn shrink(&mut self) -> bool {
        for key in ["examples", "values", "extensions"] {
            for shape in self.shapes.iter_mut().rev() {
                if shape.as_object_mut().and_then(|m| m.remove(key)).is_some() {
                    return true;
                }
            }
        }
        self.shapes.pop().is_some()
            || self.subfolders.pop().is_some()
            || self.extensions.pop().is_some()
    }
}

/// The JSON `data` of `scan`: capped, and at most [`MAX_DATA_BYTES`] long.
pub fn profile_json(p: &FolderProfile, no_examples: bool) -> Value {
    let extensions = shown_extensions(&p.extensions, no_examples);
    let mut lists = Lists {
        shapes: p
            .shapes
            .iter()
            .take(MAX_SHAPES)
            .map(|s| shape_json(s, no_examples))
            .collect(),
        subfolders: p
            .subfolders
            .iter()
            .take(MAX_SUBFOLDERS)
            .map(|s| json!({ "path": cut(&s.path), "files": s.files, "opaque": s.opaque }))
            .collect(),
        extensions: extensions_json(&extensions, MAX_EXTENSIONS),
    };
    let years: Vec<Value> = years(p)
        .into_iter()
        .map(|(year, files)| json!({ "year": year, "files": files }))
        .collect();
    let mut data = json!({
        "source": path_to_json(&p.source),
        "recursive": p.recursive,
        "totals": p.totals,
        "categories": p.categories,
        "years": years,
        "no_date": p.no_date,
        "date_sources": p.date_sources,
        "non_utf8_names": p.non_utf8_names,
        "skipped": p.skipped,
        "budget_truncated": false,
    });
    loop {
        let shapes = lists.shapes.len();
        let hidden_files: usize = p.shapes.iter().skip(shapes).map(|s| s.files).sum();
        data["name_shapes"] = json!(lists.shapes);
        data["shapes_truncated"] =
            json!({ "shapes": p.shapes.len() - shapes, "files": hidden_files });
        data["subfolders"] = json!(lists.subfolders);
        data["subfolders_truncated"] = json!(p.subfolders.len() - lists.subfolders.len());
        data["extensions"] = json!(lists.extensions);
        data["extensions_truncated"] = json!(extensions.len() - lists.extensions.len());
        if data.to_string().len() <= MAX_DATA_BYTES {
            return data;
        }
        data["budget_truncated"] = json!(true);
        if !lists.shrink() {
            // Only the folder's own path can still be this long.
            data["source"] = json!(cut(&p.source.to_string_lossy()));
            return data;
        }
    }
}

/// The human report (spec §5.3).
pub fn human_profile(p: &FolderProfile, no_examples: bool) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{}: {} file(s) ({}), {} subfolder(s)",
        one_line(p.source.display()),
        p.totals.files,
        human_bytes(p.totals.bytes),
        p.totals.subfolders
    );
    if p.totals.hand_placed > 0 {
        let _ = writeln!(out, "placed by hand earlier: {}", p.totals.hand_placed);
    }
    for c in p.categories.iter().filter(|c| c.files > 0) {
        let _ = writeln!(
            out,
            "  {:<10} {:>7}  {}",
            c.category.as_str(),
            c.files,
            human_bytes(c.bytes)
        );
    }
    if !p.extensions.is_empty() {
        let parts: Vec<String> = shown_extensions(&p.extensions, no_examples)
            .iter()
            .take(HUMAN_ROWS)
            .map(|e| match e.ext.as_str() {
                "" => format!("(none) {}", e.files),
                ext => format!("{} {}", one_line(cut(ext)), e.files),
            })
            .collect();
        let _ = writeln!(out, "extensions: {}", parts.join(", "));
    }
    let mut parts: Vec<String> = years(p)
        .into_iter()
        .map(|(year, files)| format!("{year} {files}"))
        .collect();
    if p.no_date > 0 {
        parts.push(format!("no date {}", p.no_date));
    }
    if !parts.is_empty() {
        let _ = writeln!(out, "years: {}", parts.join(", "));
    }
    if !p.shapes.is_empty() {
        let _ = writeln!(out, "name shapes:");
    }
    for s in p.shapes.iter().take(HUMAN_ROWS) {
        let (shape, pattern) = shape_texts(s, no_examples);
        let _ = writeln!(out, "  {:>7}  {}", s.files, one_line(cut(shape)));
        if let Some(pattern) = pattern {
            // Not cut: it is meant to be copied into a template.
            let _ = writeln!(out, "           name = {}", one_line(pattern));
        }
        if !no_examples && let Some(example) = s.examples.first() {
            let _ = writeln!(out, "           e.g. {}", one_line(cut(example)));
        }
    }
    if p.shapes.len() > HUMAN_ROWS {
        let _ = writeln!(out, "  … and {} more", p.shapes.len() - HUMAN_ROWS);
    }
    if !p.subfolders.is_empty() {
        let _ = writeln!(out, "subfolders:");
    }
    for s in p.subfolders.iter().take(MAX_SUBFOLDERS) {
        let count = match (s.files, s.opaque) {
            (_, true) => "never organized (project or protected)".to_owned(),
            (Some(n), false) => format!("{n} file(s)"),
            (None, false) => "not readable".to_owned(),
        };
        let _ = writeln!(out, "  {}/  {count}", one_line(cut(&s.path)));
    }
    if p.subfolders.len() > MAX_SUBFOLDERS {
        let _ = writeln!(out, "  … and {} more", p.subfolders.len() - MAX_SUBFOLDERS);
    }
    let _ = writeln!(
        out,
        "Next: write a template (dirust template path) and preview it with dirust organize {} -t <name> --dry-run --leftovers",
        one_line(p.source.display())
    );
    out
}
