#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};

use dirust_core::execute::validate::{ValidationError, validate};
use dirust_core::fsops::RealFs;
use dirust_core::journal::{Journal, OperationId, OperationStatus};
use dirust_core::paths::{AppDirs, ProtectedPaths};
use dirust_core::plan::{Action, FileStamp, OperationKind, PLAN_FORMAT_VERSION, Plan};

struct Env {
    _dir: tempfile::TempDir,
    root: PathBuf,
    dest: PathBuf,
    protected: ProtectedPaths,
    journal: Journal,
}

fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let base = canon(dir.path());
    let root = base.join("root");
    let dest = base.join("dest");
    fs::create_dir(&root).unwrap();
    fs::create_dir(&dest).unwrap();
    let home = base.join("home");
    let app = AppDirs {
        config_dir: home.join(".config/dirust"),
        data_dir: home.join(".local/share/dirust"),
    };
    let protected = ProtectedPaths::new(&home, &app);
    Env {
        _dir: dir,
        root,
        dest,
        protected,
        journal: Journal::open_in_memory().unwrap(),
    }
}

fn canon(p: &Path) -> PathBuf {
    use dirust_core::fsops::FileSystem;
    RealFs.canonicalize(p).unwrap()
}

const STAMP: FileStamp = FileStamp {
    size: 1,
    mtime_ns: 1,
};

fn organize_plan(root: &Path, dest: &Path, actions: Vec<Action>) -> Plan {
    Plan {
        format_version: PLAN_FORMAT_VERSION,
        kind: OperationKind::Organize,
        roots: vec![root.to_path_buf()],
        dest: Some(dest.to_path_buf()),
        undo_of: None,
        actions,
    }
}

fn mv(from: &Path, to: &Path) -> Action {
    Action::Move {
        from: from.to_path_buf(),
        to: to.to_path_buf(),
        stamp: STAMP,
        pinned: false,
    }
}

fn check(e: &Env, plan: &Plan) -> Result<(), ValidationError> {
    validate(plan, &e.protected, &e.journal, &RealFs)
}

#[test]
fn valid_organize_plan_passes() {
    let e = env();
    let plan = organize_plan(
        &e.root,
        &e.dest,
        vec![
            Action::CreateDir {
                path: e.dest.join("2024"),
            },
            mv(&e.root.join("a.jpg"), &e.dest.join("2024/a.jpg")),
            Action::RemoveEmptyDir {
                path: e.root.join("old"),
            },
        ],
    );
    check(&e, &plan).unwrap();
}

#[test]
fn move_outside_dest_is_rejected() {
    let e = env();
    let plan = organize_plan(
        &e.root,
        &e.dest,
        vec![mv(&e.root.join("a"), &e.root.join("b"))],
    );
    assert!(matches!(
        check(&e, &plan),
        Err(ValidationError::OutsideDest { seq: Some(0), .. })
    ));
}

#[test]
fn source_outside_root_is_rejected() {
    let e = env();
    let plan = organize_plan(
        &e.root,
        &e.dest,
        vec![mv(&e.dest.join("x"), &e.dest.join("y"))],
    );
    assert!(matches!(
        check(&e, &plan),
        Err(ValidationError::OutsideRoot { seq: Some(0), .. })
    ));
}

#[test]
fn create_dir_outside_dest_is_rejected() {
    let e = env();
    let plan = organize_plan(
        &e.root,
        &e.dest,
        vec![Action::CreateDir {
            path: e.root.join("new"),
        }],
    );
    assert!(matches!(
        check(&e, &plan),
        Err(ValidationError::OutsideDest { seq: Some(0), .. })
    ));
}

#[test]
fn relative_and_dotdot_paths_are_rejected() {
    let e = env();
    let plan = organize_plan(
        &e.root,
        &e.dest,
        vec![mv(Path::new("a.jpg"), &e.dest.join("a.jpg"))],
    );
    assert!(matches!(
        check(&e, &plan),
        Err(ValidationError::NotAbsolute { .. })
    ));
    let sneaky = PathBuf::from(format!("{}/../escape.jpg", e.dest.display()));
    let plan = organize_plan(&e.root, &e.dest, vec![mv(&e.root.join("a.jpg"), &sneaky)]);
    assert!(matches!(
        check(&e, &plan),
        Err(ValidationError::NotNormalized { .. })
    ));
}

#[cfg(unix)]
#[test]
fn protected_targets_are_rejected() {
    let e = env();
    let plan = organize_plan(
        &e.root,
        Path::new("/etc"),
        vec![mv(&e.root.join("a"), Path::new("/etc/x"))],
    );
    assert!(matches!(
        check(&e, &plan),
        Err(ValidationError::Protected { .. })
    ));
}

#[test]
fn app_data_dir_is_protected_even_inside_home() {
    let e = env();
    let home = e.root.parent().unwrap().join("home");
    let data = home.join(".local/share/dirust");
    let plan = organize_plan(
        &e.root,
        &home,
        vec![mv(&e.root.join("a"), &data.join("journal.db"))],
    );
    assert!(matches!(
        check(&e, &plan),
        Err(ValidationError::Protected { .. })
    ));
}

#[test]
fn rejects_duplicate_sources_and_self_moves() {
    let e = env();
    let a = e.root.join("a");
    let plan = organize_plan(
        &e.root,
        &e.dest,
        vec![mv(&a, &e.dest.join("1")), mv(&a, &e.dest.join("2"))],
    );
    assert!(matches!(
        check(&e, &plan),
        Err(ValidationError::DuplicateSource { seq: 1, .. })
    ));

    let plan = organize_plan(
        &e.root,
        &e.dest,
        vec![
            mv(&a, &e.dest.join("same")),
            mv(&e.root.join("b"), &e.dest.join("same")),
        ],
    );
    assert!(matches!(
        check(&e, &plan),
        Err(ValidationError::DuplicateTarget { seq: 1, .. })
    ));

    // Root and dest overlap so a self-move is otherwise legal.
    let plan = organize_plan(&e.root, &e.root, vec![mv(&a, &a)]);
    assert!(matches!(
        check(&e, &plan),
        Err(ValidationError::SelfMove { seq: 0 })
    ));
}

#[test]
fn remove_dir_outside_root_is_rejected() {
    let e = env();
    let plan = organize_plan(
        &e.root,
        &e.dest,
        vec![Action::RemoveEmptyDir {
            path: e.dest.join("x"),
        }],
    );
    assert!(matches!(
        check(&e, &plan),
        Err(ValidationError::OutsideRoot { seq: Some(0), .. })
    ));
}

#[test]
fn remove_root_itself_is_rejected() {
    let e = env();
    let plan = organize_plan(
        &e.root,
        &e.dest,
        vec![Action::RemoveEmptyDir {
            path: e.root.clone(),
        }],
    );
    assert!(matches!(
        check(&e, &plan),
        Err(ValidationError::OutsideRoot { seq: Some(0), .. })
    ));
}

#[test]
fn organize_needs_one_root_and_a_dest() {
    let e = env();
    let mut plan = organize_plan(&e.root, &e.dest, vec![]);
    plan.dest = None;
    assert!(matches!(
        check(&e, &plan),
        Err(ValidationError::MissingDest)
    ));
    let mut plan = organize_plan(&e.root, &e.dest, vec![]);
    plan.roots.clear();
    assert!(matches!(
        check(&e, &plan),
        Err(ValidationError::MissingRoot)
    ));
    let mut plan = organize_plan(&e.root, &e.dest, vec![]);
    plan.format_version = 9;
    assert!(matches!(
        check(&e, &plan),
        Err(ValidationError::UnsupportedVersion(9))
    ));
}

#[cfg(unix)]
#[test]
fn symlinked_intermediate_dir_is_rejected() {
    let e = env();
    let outside = e.root.parent().unwrap().join("outside");
    fs::create_dir(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, e.dest.join("link")).unwrap();
    let plan = organize_plan(
        &e.root,
        &e.dest,
        vec![mv(&e.root.join("a"), &e.dest.join("link/x"))],
    );
    assert!(matches!(
        check(&e, &plan),
        Err(ValidationError::OutsideDest { seq: Some(0), .. })
    ));

    let plan = organize_plan(
        &e.root,
        &e.dest,
        vec![mv(&e.root.join("a"), &e.dest.join("link/sub/deeper/x"))],
    );
    assert!(matches!(
        check(&e, &plan),
        Err(ValidationError::OutsideDest { seq: Some(0), .. })
    ));
}

#[cfg(unix)]
#[test]
fn dangling_symlink_in_target_chain_is_rejected() {
    // Final review (Important 4): a dangling link reports NotFound, but it is
    // not "a folder that doesn't exist yet": its target may appear later.
    let e = env();
    let elsewhere = e.root.parent().unwrap().join("not-yet");
    std::os::unix::fs::symlink(&elsewhere, e.dest.join("dl")).unwrap();
    for to in ["dl/x", "dl/sub/x"] {
        let plan = organize_plan(
            &e.root,
            &e.dest,
            vec![mv(&e.root.join("a"), &e.dest.join(to))],
        );
        assert!(
            matches!(check(&e, &plan), Err(ValidationError::Unresolvable { .. })),
            "{to}: {:?}",
            check(&e, &plan)
        );
    }
}

#[test]
fn moving_into_os_temp_from_outside_is_rejected() {
    let e = env();
    let outside_root =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test-roots/validate-temp");
    fs::create_dir_all(&outside_root).unwrap();
    let outside_root = canon(&outside_root);
    let plan = organize_plan(
        &outside_root,
        &e.dest,
        vec![mv(&outside_root.join("a"), &e.dest.join("a"))],
    );
    assert!(matches!(
        check(&e, &plan),
        Err(ValidationError::InTempDir { .. })
    ));
}

fn journal_organize(e: &mut Env) -> (OperationId, PathBuf, PathBuf, PathBuf, FileStamp) {
    let d = e.dest.join("d");
    let a = e.root.join("a");
    let da = d.join("a");
    let plan = organize_plan(
        &e.root,
        &e.dest,
        vec![Action::CreateDir { path: d.clone() }, mv(&a, &da)],
    );
    let op = e.journal.begin_operation(&plan).unwrap();
    let after = FileStamp {
        size: 1,
        mtime_ns: 77,
    };
    let c = e.journal.record_pending(op, 0, &plan.actions[0]).unwrap();
    e.journal.mark_done(c, None).unwrap();
    let m = e.journal.record_pending(op, 1, &plan.actions[1]).unwrap();
    e.journal.mark_done(m, Some(after)).unwrap();
    e.journal
        .finish_operation(op, OperationStatus::Completed)
        .unwrap();
    (op, d, a, da, after)
}

fn undo_plan(e: &Env, target: Option<i64>, actions: Vec<Action>) -> Plan {
    Plan {
        format_version: PLAN_FORMAT_VERSION,
        kind: OperationKind::Undo,
        roots: vec![e.dest.clone()],
        dest: Some(e.root.clone()),
        undo_of: target,
        actions,
    }
}

#[test]
fn undo_must_mirror_the_journal() {
    let mut e = env();
    let (op, d, a, da, after) = journal_organize(&mut e);
    let good = undo_plan(
        &e,
        Some(op.0),
        vec![
            Action::Move {
                from: da.clone(),
                to: a.clone(),
                stamp: after,
                pinned: false,
            },
            Action::RemoveEmptyDir { path: d.clone() },
        ],
    );
    check(&e, &good).unwrap();

    let subset = undo_plan(
        &e,
        Some(op.0),
        vec![Action::RemoveEmptyDir { path: d.clone() }],
    );
    check(&e, &subset).unwrap();

    let elsewhere = e.root.join("elsewhere");
    let bad = undo_plan(
        &e,
        Some(op.0),
        vec![Action::Move {
            from: da.clone(),
            to: elsewhere,
            stamp: after,
            pinned: false,
        }],
    );
    assert!(matches!(
        check(&e, &bad),
        Err(ValidationError::NotAnInverse { seq: 0 })
    ));

    let wrong_order = undo_plan(
        &e,
        Some(op.0),
        vec![
            Action::RemoveEmptyDir { path: d },
            Action::Move {
                from: da.clone(),
                to: a.clone(),
                stamp: after,
                pinned: false,
            },
        ],
    );
    assert!(matches!(
        check(&e, &wrong_order),
        Err(ValidationError::NotAnInverse { seq: 1 })
    ));

    let wrong_stamp = undo_plan(
        &e,
        Some(op.0),
        vec![Action::Move {
            from: da,
            to: a,
            stamp: STAMP,
            pinned: false,
        }],
    );
    assert!(matches!(
        check(&e, &wrong_stamp),
        Err(ValidationError::NotAnInverse { seq: 0 })
    ));

    let unknown = undo_plan(&e, Some(999), vec![]);
    assert!(matches!(
        check(&e, &unknown),
        Err(ValidationError::UndoTargetMissing)
    ));
    let missing = undo_plan(&e, None, vec![]);
    assert!(matches!(
        check(&e, &missing),
        Err(ValidationError::UndoTargetMissing)
    ));
}

#[test]
fn already_undone_target_is_rejected() {
    let mut e = env();
    let (op, d, ..) = journal_organize(&mut e);
    let undo = undo_plan(
        &e,
        Some(op.0),
        vec![Action::RemoveEmptyDir { path: d.clone() }],
    );
    let undo_op = e.journal.begin_operation(&undo).unwrap();
    e.journal.set_undone_by(op, undo_op).unwrap();
    let again = undo_plan(&e, Some(op.0), vec![Action::RemoveEmptyDir { path: d }]);
    assert!(matches!(
        check(&e, &again),
        Err(ValidationError::AlreadyUndone)
    ));
}

#[test]
fn undo_of_an_undo_is_rejected() {
    let mut e = env();
    let (op, d, ..) = journal_organize(&mut e);
    let undo = undo_plan(
        &e,
        Some(op.0),
        vec![Action::RemoveEmptyDir { path: d.clone() }],
    );
    let undo_op = e.journal.begin_operation(&undo).unwrap();
    let redo = undo_plan(&e, Some(undo_op.0), vec![Action::CreateDir { path: d }]);
    assert!(matches!(check(&e, &redo), Err(ValidationError::UndoOfUndo)));
}
