#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::{Duration, SystemTime};

use dirust_core::plan::{
    Action, FileStamp, OperationKind, PLAN_FORMAT_VERSION, Plan, PlanError, PlanSummary,
};
use proptest::prelude::*;

fn stamp(size: u64) -> FileStamp {
    FileStamp {
        size,
        mtime_ns: 1_700_000_000_000_000_000,
    }
}

fn sample_plan() -> Plan {
    Plan {
        format_version: PLAN_FORMAT_VERSION,
        kind: OperationKind::Organize,
        roots: vec!["/home/ana/Downloads".into()],
        dest: Some("/home/ana/Sorted".into()),
        undo_of: None,
        actions: vec![
            Action::CreateDir {
                path: "/home/ana/Sorted/2024".into(),
            },
            Action::Move {
                from: "/home/ana/Downloads/a.pdf".into(),
                to: "/home/ana/Sorted/2024/a.pdf".into(),
                stamp: stamp(10),
                pinned: false,
            },
            Action::Move {
                from: "/home/ana/Downloads/b.jpg".into(),
                to: "/home/ana/Sorted/2024/b.jpg".into(),
                stamp: stamp(5),
                pinned: false,
            },
            Action::RemoveEmptyDir {
                path: "/home/ana/Downloads/old".into(),
            },
        ],
    }
}

#[test]
fn utf8_path_serializes_as_plain_string() {
    let action = Action::CreateDir {
        path: "/tmp/año 📁".into(),
    };
    let json = serde_json::to_string(&action).unwrap();
    assert!(json.contains(r#""path":"/tmp/año 📁""#), "{json}");
}

#[cfg(unix)]
#[test]
fn non_utf8_unix_path_roundtrips() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    let path = std::path::PathBuf::from(OsString::from_vec(b"/tmp/bad\xff".to_vec()));
    let mut plan = sample_plan();
    plan.actions = vec![Action::CreateDir { path }];
    let json = plan.to_json().unwrap();
    assert!(
        json.contains(r#""unix_bytes": "2f746d702f626164ff""#),
        "{json}"
    );
    let back = Plan::from_json(&json).unwrap();
    assert_eq!(back, plan);
}

#[test]
fn plan_roundtrips_through_json() {
    let plan = sample_plan();
    let back = Plan::from_json(&plan.to_json().unwrap()).unwrap();
    assert_eq!(back, plan);
}

#[test]
fn rejects_unsupported_version() {
    let json = sample_plan()
        .to_json()
        .unwrap()
        .replace(r#""format_version": 1"#, r#""format_version": 2"#);
    assert!(matches!(
        Plan::from_json(&json),
        Err(PlanError::UnsupportedVersion(2))
    ));
}

#[test]
fn rejects_unknown_action_and_fields() {
    let json = sample_plan()
        .to_json()
        .unwrap()
        .replace(r#""op": "create_dir""#, r#""op": "format_disk""#);
    assert!(matches!(Plan::from_json(&json), Err(PlanError::Json(_))));

    let json = sample_plan()
        .to_json()
        .unwrap()
        .replacen('{', r#"{"evil": 1,"#, 1);
    assert!(matches!(Plan::from_json(&json), Err(PlanError::Json(_))));

    let json = sample_plan().to_json().unwrap().replace(
        r#""op": "create_dir","#,
        r#""op": "create_dir", "mode": 777,"#,
    );
    assert!(matches!(Plan::from_json(&json), Err(PlanError::Json(_))));
}

#[test]
fn stamp_handles_pre_epoch_mtime() {
    let dir = tempfile::tempdir().unwrap();
    let file_path = dir.path().join("old.txt");
    std::fs::write(&file_path, b"hello").unwrap();
    let t1960 = SystemTime::UNIX_EPOCH - Duration::from_secs(315_619_200);
    let file = std::fs::File::options()
        .write(true)
        .open(&file_path)
        .unwrap();
    file.set_modified(t1960).unwrap();
    drop(file);

    let s = FileStamp::from_metadata(&std::fs::metadata(&file_path).unwrap()).unwrap();
    assert_eq!(s.size, 5);
    assert!(s.mtime_ns < 0, "{}", s.mtime_ns);
    let back: FileStamp = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
    assert_eq!(back, s);
}

#[test]
fn summary_counts_actions() {
    let plan = sample_plan();
    assert_eq!(
        plan.summary(),
        PlanSummary {
            create_dirs: 1,
            moves: 2,
            remove_dirs: 1,
            bytes_moved: 15,
            pins: 0
        }
    );
    assert!(!plan.is_destructive());
    assert!(plan.actions.iter().all(|a| !a.is_destructive()));
}

proptest! {
    #[test]
    fn from_json_rejects_garbage_without_panicking(s in ".{0,4096}") {
        prop_assert!(Plan::from_json(&s).is_err());
    }

    #[test]
    fn truncated_plan_json_is_rejected(cut in 0usize..10_000) {
        let json = sample_plan().to_json().unwrap();
        let cut = cut % json.len();
        if let Some(prefix) = json.get(..cut) {
            prop_assert!(Plan::from_json(prefix).is_err());
        }
    }
}

#[test]
fn huge_junk_is_rejected() {
    let junk = "[".repeat(10 * 1024 * 1024);
    assert!(Plan::from_json(&junk).is_err());
}
