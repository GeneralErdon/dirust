//! Plans saved for review: `organize` without approval writes the plan here
//! so an agent can apply exactly what it reviewed.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use jiff::Timestamp;
use jiff::tz::TimeZone;

use crate::paths::AppDirs;
use crate::plan::{OperationKind, Plan};

/// `data_dir/plans`.
pub fn plans_dir(dirs: &AppDirs) -> PathBuf {
    dirs.data_dir.join("plans")
}

/// Kinds whose saved plans [`prune_plans`] may delete.
const KINDS: [OperationKind; 2] = [OperationKind::Organize, OperationKind::Undo];

/// Save `plan` as `<kind>-<YYYYMMDDTHHMMSSZ>-<4 hex>.json` in `dir`
/// (created if needed). Never overwrites: a taken name is retried.
pub fn save_plan(dir: &Path, plan: &Plan, now: SystemTime) -> io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let text = plan.to_json().map_err(io::Error::other)?;
    let stamp = Timestamp::try_from(now)
        .map(|t| {
            let dt = t.to_zoned_datetime(TimeZone::UTC).datetime();
            format!(
                "{:04}{:02}{:02}T{:02}{:02}{:02}Z",
                dt.year(),
                dt.month(),
                dt.day(),
                dt.hour(),
                dt.minute(),
                dt.second()
            )
        })
        .unwrap_or_else(|_| "00000000T000000Z".to_owned());
    let nanos = now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let mut last_err = None;
    for attempt in 0u32..6 {
        let seed = format!("{nanos}-{}-{attempt}-{}", std::process::id(), text.len());
        let hash = blake3::hash(seed.as_bytes());
        let hex: String = hash.to_hex().chars().take(4).collect();
        let path = dir.join(format!("{}-{stamp}-{hex}.json", plan.kind.as_str()));
        match std::fs::File::options()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut file) => {
                file.write_all(text.as_bytes())?;
                file.sync_all()?;
                return Ok(path);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => last_err = Some(e),
            Err(e) => return Err(e),
        }
    }
    Err(last_err.unwrap_or_else(|| io::Error::other("no free plan file name")))
}

/// Whether `name` looks like a file [`save_plan`] writes.
fn is_saved_plan_name(name: &str) -> bool {
    name.ends_with(".json")
        && KINDS
            .iter()
            .any(|k| name.starts_with(&format!("{}-", k.as_str())))
}

/// Delete saved plans in `dir` older than `max_age`; other files are kept.
/// Returns how many were deleted. A missing `dir` is not an error.
pub fn prune_plans(dir: &Path, now: SystemTime, max_age: Duration) -> io::Result<usize> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e),
    };
    let mut removed = 0;
    for entry in entries {
        let entry = entry?;
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if !is_saved_plan_name(&name) {
            continue;
        }
        let meta = entry.path().symlink_metadata()?;
        if !meta.is_file() {
            continue;
        }
        let old = meta
            .modified()
            .ok()
            .and_then(|m| now.duration_since(m).ok())
            .is_some_and(|age| age > max_age);
        if old {
            std::fs::remove_file(entry.path())?;
            removed += 1;
        }
    }
    Ok(removed)
}
