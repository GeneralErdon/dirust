//! `dirust usage` output: JSON and the report for people (M3 design §4).

use std::fmt::Write as _;
use std::path::{Component, Path};

use dirust_core::pathcodec::path_to_json;
use dirust_core::usage::{NotCounted, Tree, Usage};
use serde_json::{Value, json};

use crate::output::{human_bytes, one_line};

/// Characters of a full bar.
const BAR_WIDTH: usize = 20;

/// A path relative to the source: `/`-joined, or the lossless codec when it
/// is not valid UTF-8.
fn path_json(path: &Path) -> Value {
    slashed(path).map_or_else(|| path_to_json(path), Value::String)
}

fn slashed(path: &Path) -> Option<String> {
    let parts = path
        .components()
        .map(|c| match c {
            Component::Normal(name) => name.to_str(),
            _ => None,
        })
        .collect::<Option<Vec<&str>>>()?;
    Some(parts.join("/"))
}

fn not_counted_json(entries: &NotCounted) -> Value {
    let paths: Vec<Value> = entries.paths.iter().map(|p| path_json(p)).collect();
    json!({ "count": entries.count, "paths": paths })
}

/// The JSON `data` of `usage`.
pub fn usage_json(u: &Usage, tree: &Tree, depth: usize, top: usize) -> Value {
    let folders: Vec<Value> = u
        .largest_folders
        .iter()
        .map(
            |f| json!({ "path": path_json(&f.path), "disk_bytes": f.disk_bytes, "files": f.files }),
        )
        .collect();
    let files: Vec<Value> = u
        .largest_files
        .iter()
        .map(|f| {
            json!({
                "path": path_json(&f.path),
                "disk_bytes": f.disk_bytes,
                "apparent_bytes": f.apparent_bytes,
            })
        })
        .collect();
    let rows: Vec<Value> = tree
        .rows
        .iter()
        .map(|row| {
            let mut v = json!({
                "path": path_json(&row.path),
                "depth": row.depth,
                "disk_bytes": row.disk_bytes,
                "own_bytes": row.own_bytes,
                "files": row.files,
            });
            if let Some(smaller) = &row.smaller {
                v["smaller"] = json!(smaller);
            }
            v
        })
        .collect();
    let mut data = json!({
        "source": path_to_json(&u.source),
        "depth": depth,
        "top": top,
        "totals": u.totals,
        "overhead_bytes": u.overhead_bytes,
        "categories": u.categories,
        "largest_folders": folders,
        "largest_files": files,
        "tree": rows,
        "own_bytes": tree.own_bytes,
        "not_counted": {
            "unreadable": not_counted_json(&u.unreadable),
            "other_filesystems": not_counted_json(&u.other_filesystems),
        },
    });
    if depth > 0 {
        data["smaller"] = json!(tree.smaller);
    }
    data
}

/// `part` of `total` in `steps`, rounded to the nearest.
fn scaled(part: u64, total: u64, steps: usize) -> usize {
    let (part, total) = (u128::from(part), u128::from(total.max(1)));
    usize::try_from((part * steps as u128 + total / 2) / total).map_or(steps, |n| n.min(steps))
}

fn percent(part: u64, total: u64) -> String {
    match scaled(part, total, 100) {
        0 if part > 0 => "<1%".to_owned(),
        n => format!("{n}%"),
    }
}

fn bar(part: u64, total: u64) -> String {
    let full = scaled(part, total, BAR_WIDTH);
    format!("{}{}", "█".repeat(full), "░".repeat(BAR_WIDTH - full))
}

/// Size, share and bar of one line. Numbers go first, so no name can break
/// the columns.
fn columns(part: u64, total: u64) -> String {
    format!(
        "{:>10}  {:>4}  {}",
        human_bytes(part),
        percent(part, total),
        bar(part, total)
    )
}

fn list_not_counted(out: &mut String, why: &str, entries: &NotCounted) {
    if entries.count == 0 {
        return;
    }
    let _ = writeln!(out, "{why}: {}", entries.count);
    for path in &entries.paths {
        let _ = writeln!(out, "  {}", one_line(path.display()));
    }
    let more = entries.count - entries.paths.len() as u64;
    if more > 0 {
        let _ = writeln!(out, "  … and {more} more");
    }
}

/// The report for people.
pub fn human_usage(u: &Usage, tree: &Tree) -> String {
    let total = u.totals.disk_bytes;
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{}: {}{} on disk, {} file(s), {} folder(s)",
        one_line(u.source.display()),
        if u.unreadable.count > 0 {
            "at least "
        } else {
            ""
        },
        human_bytes(total),
        u.totals.files,
        u.totals.folders
    );
    let (unreadable, elsewhere) = (u.unreadable.count, u.other_filesystems.count);
    if unreadable + elsewhere > 0 {
        let _ = writeln!(
            out,
            "not counted: {unreadable} unreadable, {elsewhere} on other filesystems or btrfs subvolumes (listed below)"
        );
    }
    if u.totals.hard_links > 0 {
        let _ = writeln!(
            out,
            "{} more hard link(s) to files already counted: each file counts only in the first folder found, so other folders with it show less",
            u.totals.hard_links
        );
    }
    if total == 0 && u.totals.apparent_bytes > 0 {
        let _ = writeln!(
            out,
            "the filesystem reports no space used; the files are {} long",
            human_bytes(u.totals.apparent_bytes)
        );
    }
    if !tree.rows.is_empty() {
        out.push('\n');
        human_tree(&mut out, tree, total);
    }
    if !u.categories.is_empty() {
        let _ = writeln!(out, "\ncategories:");
    }
    for c in &u.categories {
        let _ = writeln!(
            out,
            "{}  {} ({} file(s))",
            columns(c.disk_bytes, total),
            c.category.as_str(),
            c.files
        );
    }
    if !u.largest_folders.is_empty() {
        let _ = writeln!(out, "\nlargest folders:");
    }
    for f in &u.largest_folders {
        let _ = writeln!(
            out,
            "{:>10}  {}/",
            human_bytes(f.disk_bytes),
            one_line(f.path.display())
        );
    }
    if !u.largest_files.is_empty() {
        let _ = writeln!(out, "\nlargest files:");
    }
    for f in &u.largest_files {
        let _ = writeln!(
            out,
            "{:>10}  {}",
            human_bytes(f.disk_bytes),
            one_line(f.path.display())
        );
    }
    if unreadable + elsewhere > 0 {
        out.push('\n');
    }
    list_not_counted(&mut out, "unreadable", &u.unreadable);
    list_not_counted(
        &mut out,
        "on other filesystems or btrfs subvolumes",
        &u.other_filesystems,
    );
    out
}

fn human_tree(out: &mut String, tree: &Tree, total: u64) {
    let smaller_line = |out: &mut String, level: usize, smaller: &dirust_core::usage::Smaller| {
        if smaller.folders > 0 {
            let _ = writeln!(
                out,
                "{}  {}({} smaller folder(s))",
                columns(smaller.disk_bytes, total),
                "  ".repeat(level),
                smaller.folders
            );
        }
    };
    // Folders whose subfolders are being printed, to close each with its rest.
    let mut open = Vec::new();
    for row in &tree.rows {
        while let Some((depth, smaller)) = open.pop_if(|(depth, _)| *depth >= row.depth) {
            smaller_line(out, depth, smaller);
        }
        let name = row.path.file_name().unwrap_or_default();
        let _ = writeln!(
            out,
            "{}  {}{}/",
            columns(row.disk_bytes, total),
            "  ".repeat(row.depth - 1),
            one_line(name.display())
        );
        if let Some(smaller) = &row.smaller {
            open.push((row.depth, smaller));
        }
    }
    while let Some((depth, smaller)) = open.pop() {
        smaller_line(out, depth, smaller);
    }
    smaller_line(out, 0, &tree.smaller);
    let _ = writeln!(
        out,
        "{}  (directly in this folder)",
        columns(tree.own_bytes, total)
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shares_and_bars() {
        assert_eq!(percent(0, 0), "0%");
        assert_eq!(percent(1, 1000), "<1%");
        assert_eq!(percent(1, 3), "33%");
        assert_eq!(percent(u64::MAX, u64::MAX), "100%");
        assert_eq!(bar(0, 0).chars().filter(|c| *c == '█').count(), 0);
        assert_eq!(bar(1, 2).chars().filter(|c| *c == '█').count(), 10);
        assert_eq!(bar(5, 5).chars().count(), BAR_WIDTH);
    }
}
