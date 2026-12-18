//! The `organize` summary: compact JSON for agents (spec §8) and the human
//! preview (spec §7.8), both built from the engine's `PlanReport`.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Component, Path};

use dirust_core::organize::report::{FolderSummary, PlanReport};
use dirust_core::plan::{Action, Plan};
use serde_json::{Map, Value, json};

use crate::output::human_bytes;

/// Most destination folders listed (special folders first).
pub const MAX_FOLDERS: usize = 50;
/// Most source folders listed.
pub const MAX_SOURCES: usize = 10;
/// Most `no_rule` extensions listed.
pub const MAX_EXTENSIONS: usize = 10;
/// Most skip, rename and removed-folder examples listed.
pub const MAX_EXAMPLES: usize = 10;

/// `path` relative to `base` with `/` separators; `.` for `base` itself.
pub fn rel(path: &Path, base: &Path) -> String {
    let Ok(rest) = path.strip_prefix(base) else {
        return path.to_string_lossy().into_owned();
    };
    let parts: Vec<_> = rest
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy()),
            _ => None,
        })
        .collect();
    if parts.is_empty() {
        ".".to_owned()
    } else {
        parts.join("/")
    }
}

/// The folders to list, at most [`MAX_FOLDERS`], in report order. Special
/// folders (fallback or sanitized) take the places first, then the largest
/// others. Returns them and how many were left out.
fn capped_folders(report: &PlanReport) -> (Vec<&FolderSummary>, usize) {
    let specials = report.folders.iter().filter(|f| f.special).count();
    let mut special_room = specials.min(MAX_FOLDERS);
    let mut other_room = MAX_FOLDERS - special_room;
    let listed: Vec<&FolderSummary> = report
        .folders
        .iter()
        .filter(|f| {
            let room = if f.special {
                &mut special_room
            } else {
                &mut other_room
            };
            if *room == 0 {
                return false;
            }
            *room -= 1;
            true
        })
        .collect();
    let truncated = report.folders.len() - listed.len();
    (listed, truncated)
}

/// Compact JSON summary (spec §8). `result` is `null`; the caller fills it
/// after applying.
pub fn summary_json(
    report: &PlanReport,
    plan: &Plan,
    dry_run: bool,
    plan_file: Option<&Path>,
    detail: bool,
) -> Value {
    let totals = plan.summary();
    let (folders, folders_truncated) = capped_folders(report);
    let folders: Vec<Value> = folders
        .iter()
        .map(|f| {
            json!({
                "path": rel(&report.dest.join(&f.path), &report.dest),
                "files": f.files,
                "bytes": f.bytes,
                "new": f.new,
                "special": f.special,
                "examples": f.examples,
            })
        })
        .collect();
    let sources: Vec<Value> = report
        .sources
        .iter()
        .take(MAX_SOURCES)
        .map(|s| {
            json!({
                "path": rel(&report.source.join(&s.path), &report.source),
                "files": s.files,
            })
        })
        .collect();

    let mut by_reason: BTreeMap<&str, usize> = BTreeMap::new();
    for skip in &report.skipped {
        *by_reason.entry(skip.reason.as_str()).or_default() += 1;
    }
    let mut extensions: Vec<(&String, &usize)> = report.no_rule_extensions.iter().collect();
    extensions.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
    let no_rule_extensions: Map<String, Value> = extensions
        .into_iter()
        .take(MAX_EXTENSIONS)
        .map(|(ext, n)| (ext.clone(), json!(n)))
        .collect();
    let skip_examples: Vec<Value> = report
        .skipped
        .iter()
        .take(MAX_EXAMPLES)
        .map(|s| json!({ "path": rel(&s.path, &report.source), "reason": s.reason.as_str() }))
        .collect();
    let renamed: Vec<Value> = report
        .renamed
        .iter()
        .take(MAX_EXAMPLES)
        .map(|r| {
            json!({
                "from": rel(&r.from, &report.source),
                "to": rel(&r.to, &report.dest),
            })
        })
        .collect();
    let removed: Vec<Value> = report
        .removed_dirs
        .iter()
        .take(MAX_EXAMPLES)
        .map(|d| json!(rel(d, &report.source)))
        .collect();

    let mut data = json!({
        "template": report.template,
        "source": dirust_core::pathcodec::path_to_json(&report.source),
        "dest": dirust_core::pathcodec::path_to_json(&report.dest),
        "recursive": report.recursive,
        "folder_language": report.folder_language,
        "dry_run": dry_run,
        "plan_file": plan_file.map(dirust_core::pathcodec::path_to_json),
        "totals": {
            "files": totals.moves,
            "bytes": totals.bytes_moved,
            "create_dirs": totals.create_dirs,
            "moves": totals.moves,
            "remove_dirs": totals.remove_dirs,
            "already_placed": report.already_placed,
        },
        "folders": folders,
        "folders_truncated": folders_truncated,
        "sources": sources,
        "date_sources": report.date_sources,
        "skipped": {
            "total": report.skipped.len(),
            "by_reason": by_reason,
            "no_rule_extensions": no_rule_extensions,
            "examples": skip_examples,
        },
        "renamed": { "total": report.renamed.len(), "examples": renamed },
        "removed_dirs": { "total": report.removed_dirs.len(), "examples": removed },
        "result": null,
    });
    if detail && let Value::Object(map) = &mut data {
        map.insert(
            "actions".to_owned(),
            serde_json::to_value(&plan.actions).unwrap_or(Value::Null),
        );
    }
    data
}

/// One action with paths relative to the source/destination.
fn describe_rel(action: &Action, report: &PlanReport) -> String {
    match action {
        Action::CreateDir { path } => format!("create folder {}/", rel(path, &report.dest)),
        Action::Move { from, to, .. } => format!(
            "move {} -> {}",
            rel(from, &report.source),
            rel(to, &report.dest)
        ),
        Action::RemoveEmptyDir { path } => {
            format!("remove empty folder {}/", rel(path, &report.source))
        }
        Action::Pin { path, .. } => format!("keep {} (placed by hand)", rel(path, &report.dest)),
        _ => "unknown action".to_owned(),
    }
}

/// Human preview (spec §7.8): totals, then every action when there are at
/// most `list_threshold`, else one line per destination folder; then skips
/// by reason and renames.
pub fn human_preview(report: &PlanReport, plan: &Plan, list_threshold: usize) -> String {
    let s = plan.summary();
    let mut out = String::new();
    let _ = writeln!(
        out,
        "organize {} -> {} (template {}, folders in {})",
        report.source.display(),
        report.dest.display(),
        report.template,
        report.folder_language.as_str()
    );
    let _ = writeln!(
        out,
        "{} file(s) to move ({}), {} folder(s) to create, {} empty folder(s) to remove, {} already in place",
        s.moves,
        human_bytes(s.bytes_moved),
        s.create_dirs,
        s.remove_dirs,
        report.already_placed
    );
    if plan.actions.len() <= list_threshold {
        for action in &plan.actions {
            let _ = writeln!(out, "  {}", describe_rel(action, report));
        }
    } else {
        for f in &report.folders {
            let _ = writeln!(
                out,
                "  {}/  {} file(s), {}{}",
                rel(&report.dest.join(&f.path), &report.dest),
                f.files,
                human_bytes(f.bytes),
                if f.new { " (new)" } else { "" }
            );
        }
    }
    if !report.skipped.is_empty() {
        let mut by_reason: BTreeMap<&str, usize> = BTreeMap::new();
        for skip in &report.skipped {
            *by_reason.entry(skip.reason.as_str()).or_default() += 1;
        }
        let parts: Vec<String> = by_reason
            .iter()
            .map(|(reason, n)| format!("{reason} {n}"))
            .collect();
        let _ = writeln!(
            out,
            "left in place: {} ({})",
            report.skipped.len(),
            parts.join(", ")
        );
    }
    if !report.renamed.is_empty() {
        let _ = writeln!(
            out,
            "renamed to avoid a name clash: {}",
            report.renamed.len()
        );
        for r in report.renamed.iter().take(MAX_EXAMPLES) {
            let _ = writeln!(
                out,
                "  {} -> {}",
                rel(&r.from, &report.source),
                rel(&r.to, &report.dest)
            );
        }
    }
    out
}
