#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use dirust_core::paths::AppDirs;
use dirust_core::plan::{OperationKind, PLAN_FORMAT_VERSION, Plan};
use dirust_core::plan_store::{plans_dir, prune_plans, save_plan};

fn plan(kind: OperationKind) -> Plan {
    Plan {
        format_version: PLAN_FORMAT_VERSION,
        kind,
        roots: vec![PathBuf::from("/r")],
        dest: Some(PathBuf::from("/r")),
        undo_of: None,
        actions: vec![],
    }
}

fn set_mtime(path: &std::path::Path, ago: Duration) {
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(SystemTime::now() - ago)
        .unwrap();
}

#[test]
fn save_never_overwrites_and_names_by_kind() {
    let dir = tempfile::tempdir().unwrap();
    let plans = dir.path().join("plans");
    let now = SystemTime::now();
    let a = save_plan(&plans, &plan(OperationKind::Organize), now).unwrap();
    let b = save_plan(&plans, &plan(OperationKind::Organize), now).unwrap();
    assert_ne!(a, b);
    for p in [&a, &b] {
        let name = p.file_name().unwrap().to_str().unwrap();
        assert!(
            name.starts_with("organize-") && name.ends_with(".json"),
            "{name}"
        );
        assert_eq!(
            Plan::from_json(&fs::read_to_string(p).unwrap()).unwrap(),
            plan(OperationKind::Organize)
        );
    }
    let u = save_plan(&plans, &plan(OperationKind::Undo), now).unwrap();
    assert!(
        u.file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("undo-")
    );
}

#[test]
fn prune_only_touches_old_saved_plans() {
    let dir = tempfile::tempdir().unwrap();
    let plans = dir.path().join("plans");
    let now = SystemTime::now();
    let old = save_plan(&plans, &plan(OperationKind::Organize), now).unwrap();
    let fresh = save_plan(&plans, &plan(OperationKind::Organize), now).unwrap();
    let notes = plans.join("notes.txt");
    fs::write(&notes, b"keep").unwrap();
    set_mtime(&old, Duration::from_secs(8 * 86_400));
    set_mtime(&fresh, Duration::from_secs(86_400));
    set_mtime(&notes, Duration::from_secs(30 * 86_400));
    let removed = prune_plans(&plans, now, Duration::from_secs(7 * 86_400)).unwrap();
    assert_eq!(removed, 1);
    assert!(!old.exists());
    assert!(fresh.exists());
    assert!(notes.exists());
}

#[test]
fn prune_of_missing_dir_is_zero() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        prune_plans(&dir.path().join("none"), SystemTime::now(), Duration::ZERO).unwrap(),
        0
    );
}

#[test]
fn plans_dir_is_in_data_dir() {
    let dirs = AppDirs {
        config_dir: PathBuf::from("/c"),
        data_dir: PathBuf::from("/d"),
    };
    assert_eq!(plans_dir(&dirs), PathBuf::from("/d/plans"));
}
