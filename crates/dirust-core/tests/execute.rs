#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use dirust_core::execute::{ActionOutcome, ApplyContext, ApplyError, SkipReason, apply};
use dirust_core::fsops::faulty::{Fault, FaultyFs, FsOp};
use dirust_core::fsops::{FileSystem, RealFs};
use dirust_core::journal::{ActionStatus, OperationStatus};
use dirust_core::paths::{AppDirs, ProtectedPaths};
use dirust_core::plan::{Action, OperationKind, PLAN_FORMAT_VERSION, Plan};
use dirust_core::progress::{CancelToken, Event, NoProgress, ProgressSink};
use dirust_core::session::Session;

struct World {
    _dir: tempfile::TempDir,
    base: PathBuf,
    root: PathBuf,
    sorted: PathBuf,
    protected: ProtectedPaths,
}

impl World {
    fn new() -> World {
        let dir = tempfile::tempdir().unwrap();
        let base = RealFs.canonicalize(dir.path()).unwrap();
        let root = base.join("root");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("a.txt"), b"alpha").unwrap();
        fs::write(root.join("b.jpg"), b"bravo!").unwrap();
        let home = base.join("home");
        let app = AppDirs {
            config_dir: base.join("cfg"),
            data_dir: base.join("data"),
        };
        let protected = ProtectedPaths::new(&home, &app);
        let sorted = root.join("sorted");
        World {
            _dir: dir,
            base,
            root,
            sorted,
            protected,
        }
    }

    fn session(&self, fs: &dyn FileSystem) -> Session {
        Session::open_at(
            &self.base.join("data/apply.lock"),
            &self.base.join("data/journal.db"),
            fs,
        )
        .unwrap()
    }

    fn mv(&self, name: &str) -> Action {
        let from = self.root.join(name);
        let stamp = RealFs.entry(&from).unwrap().1;
        Action::Move {
            from,
            to: self.sorted.join(name),
            stamp,
        }
    }

    fn plan(&self) -> Plan {
        Plan {
            format_version: PLAN_FORMAT_VERSION,
            kind: OperationKind::Organize,
            roots: vec![self.root.clone()],
            dest: Some(self.sorted.clone()),
            undo_of: None,
            actions: vec![
                Action::CreateDir {
                    path: self.sorted.clone(),
                },
                self.mv("a.txt"),
                self.mv("b.jpg"),
            ],
        }
    }
}

#[derive(Default)]
struct CountingProgress(AtomicUsize);
impl ProgressSink for CountingProgress {
    fn on_event(&self, _event: Event<'_>) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

fn run(
    w: &World,
    fs: &dyn FileSystem,
    session: &mut Session,
    plan: &Plan,
    progress: &dyn ProgressSink,
    cancel: &CancelToken,
) -> Result<dirust_core::execute::ApplyReport, ApplyError> {
    apply(
        plan,
        ApplyContext {
            fs,
            session,
            protected: &w.protected,
            progress,
            cancel,
        },
    )
}

fn exists(p: &Path) -> bool {
    p.symlink_metadata().is_ok()
}

#[test]
fn happy_path_moves_and_journals_everything() {
    let w = World::new();
    let mut s = w.session(&RealFs);
    let plan = w.plan();
    let progress = CountingProgress::default();
    let report = run(
        &w,
        &RealFs,
        &mut s,
        &plan,
        &progress,
        &CancelToken::default(),
    )
    .unwrap();
    assert_eq!(report.status, OperationStatus::Completed);
    assert_eq!(fs::read(w.sorted.join("a.txt")).unwrap(), b"alpha");
    assert_eq!(fs::read(w.sorted.join("b.jpg")).unwrap(), b"bravo!");
    assert!(!exists(&w.root.join("a.txt")));
    let rows = s.journal().actions(report.operation).unwrap();
    assert_eq!(rows.len(), 3);
    assert!(rows.iter().all(|r| r.status == ActionStatus::Done));
    assert!(rows[1].after.is_some());
    assert_eq!(
        progress.0.load(Ordering::SeqCst),
        2 + 2 * plan.actions.len()
    );
    assert_eq!(
        s.journal()
            .operation(report.operation)
            .unwrap()
            .unwrap()
            .status,
        OperationStatus::Completed
    );
}

#[test]
fn existing_dir_is_unchanged_not_partial() {
    let w = World::new();
    fs::create_dir(&w.sorted).unwrap();
    let mut s = w.session(&RealFs);
    let report = run(
        &w,
        &RealFs,
        &mut s,
        &w.plan(),
        &NoProgress,
        &CancelToken::default(),
    )
    .unwrap();
    assert!(matches!(
        report.outcomes[0],
        ActionOutcome::Unchanged { seq: 0 }
    ));
    assert_eq!(report.status, OperationStatus::Completed);
    let rows = s.journal().actions(report.operation).unwrap();
    assert_eq!(rows[0].status, ActionStatus::Skipped);
    assert_eq!(rows[0].reason.as_deref(), Some("already_existed"));
}

#[test]
fn stale_plan_is_refused_before_touching_disk() {
    let w = World::new();
    let plan = w.plan();
    fs::write(w.root.join("a.txt"), b"alpha, edited").unwrap();
    let mut s = w.session(&RealFs);
    let err = run(
        &w,
        &RealFs,
        &mut s,
        &plan,
        &NoProgress,
        &CancelToken::default(),
    )
    .unwrap_err();
    assert!(
        matches!(&err, ApplyError::StalePlan { path } if *path == w.root.join("a.txt")),
        "{err:?}"
    );
    assert!(!exists(&w.sorted));
    assert!(exists(&w.root.join("b.jpg")));
    assert!(s.journal().list_operations(10).unwrap().is_empty());
}

#[test]
fn invalid_plan_is_refused_before_touching_disk() {
    let w = World::new();
    let mut plan = w.plan();
    plan.actions.push(Action::RemoveEmptyDir {
        path: w.root.clone(),
    });
    let mut s = w.session(&RealFs);
    let err = run(
        &w,
        &RealFs,
        &mut s,
        &plan,
        &NoProgress,
        &CancelToken::default(),
    )
    .unwrap_err();
    assert!(matches!(err, ApplyError::Invalid(_)), "{err:?}");
    assert!(!exists(&w.sorted));
    assert!(s.journal().list_operations(10).unwrap().is_empty());
}

#[test]
fn existing_destination_is_skipped_and_reported() {
    let w = World::new();
    let plan = w.plan();
    fs::create_dir(&w.sorted).unwrap();
    fs::write(w.sorted.join("a.txt"), b"someone else's").unwrap();
    let mut s = w.session(&RealFs);
    let report = run(
        &w,
        &RealFs,
        &mut s,
        &plan,
        &NoProgress,
        &CancelToken::default(),
    )
    .unwrap();
    assert_eq!(report.status, OperationStatus::Partial);
    assert!(matches!(
        report.outcomes[1],
        ActionOutcome::Skipped {
            seq: 1,
            reason: SkipReason::DestinationExists
        }
    ));
    assert_eq!(fs::read(w.sorted.join("a.txt")).unwrap(), b"someone else's");
    assert_eq!(fs::read(w.root.join("a.txt")).unwrap(), b"alpha");
    assert_eq!(fs::read(w.sorted.join("b.jpg")).unwrap(), b"bravo!");
}

#[test]
fn create_dir_failure_stops_the_plan() {
    let w = World::new();
    let faulty = FaultyFs::new(RealFs);
    faulty.inject(Fault::FailOp {
        op: FsOp::CreateDir,
        path: w.sorted.clone(),
        kind: ErrorKind::PermissionDenied,
    });
    let mut s = w.session(&faulty);
    let report = run(
        &w,
        &faulty,
        &mut s,
        &w.plan(),
        &NoProgress,
        &CancelToken::default(),
    )
    .unwrap();
    assert_eq!(report.status, OperationStatus::Stopped);
    assert!(matches!(
        report.outcomes[0],
        ActionOutcome::Failed { seq: 0, .. }
    ));
    assert_eq!(report.outcomes.len(), 1);
    assert!(exists(&w.root.join("a.txt")) && exists(&w.root.join("b.jpg")));
    let rows = s.journal().actions(report.operation).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].status, ActionStatus::Failed);
}

#[test]
fn create_dir_over_a_file_stops_the_plan() {
    let w = World::new();
    let plan = w.plan();
    fs::write(&w.sorted, b"i am a file").unwrap();
    let mut s = w.session(&RealFs);
    let report = run(
        &w,
        &RealFs,
        &mut s,
        &plan,
        &NoProgress,
        &CancelToken::default(),
    )
    .unwrap();
    assert_eq!(report.status, OperationStatus::Stopped);
    assert_eq!(fs::read(&w.sorted).unwrap(), b"i am a file");
}

#[test]
fn journal_failure_stops_immediately() {
    let w = World::new();
    let mut s = w.session(&RealFs);
    s.journal_mut().fail_writes_after(3);
    let plan = w.plan();
    let err = run(
        &w,
        &RealFs,
        &mut s,
        &plan,
        &NoProgress,
        &CancelToken::default(),
    )
    .unwrap_err();
    assert!(matches!(err, ApplyError::Journal(_)), "{err:?}");
    for name in ["a.txt", "b.jpg"] {
        assert!(
            exists(&w.root.join(name)) ^ exists(&w.sorted.join(name)),
            "{name} lost or duplicated"
        );
    }
}

#[test]
fn move_io_failure_is_failed_and_continues() {
    let w = World::new();
    let faulty = FaultyFs::new(RealFs);
    faulty.inject(Fault::FailOp {
        op: FsOp::Rename,
        path: w.root.join("a.txt"),
        kind: ErrorKind::PermissionDenied,
    });
    let mut s = w.session(&faulty);
    let report = run(
        &w,
        &faulty,
        &mut s,
        &w.plan(),
        &NoProgress,
        &CancelToken::default(),
    )
    .unwrap();
    assert_eq!(report.status, OperationStatus::Partial);
    assert!(matches!(
        report.outcomes[1],
        ActionOutcome::Failed { seq: 1, .. }
    ));
    assert!(matches!(report.outcomes[2], ActionOutcome::Done { seq: 2 }));
    assert!(exists(&w.root.join("a.txt")));
}

#[test]
fn remove_non_empty_dir_is_skipped() {
    let w = World::new();
    let old = w.root.join("old");
    fs::create_dir(&old).unwrap();
    fs::write(old.join("keep"), b"k").unwrap();
    let mut plan = w.plan();
    plan.actions
        .push(Action::RemoveEmptyDir { path: old.clone() });
    plan.actions.push(Action::RemoveEmptyDir {
        path: w.root.join("gone"),
    });
    let mut s = w.session(&RealFs);
    let report = run(
        &w,
        &RealFs,
        &mut s,
        &plan,
        &NoProgress,
        &CancelToken::default(),
    )
    .unwrap();
    assert!(matches!(
        report.outcomes[3],
        ActionOutcome::Skipped {
            seq: 3,
            reason: SkipReason::DirNotEmpty
        }
    ));
    assert!(matches!(
        report.outcomes[4],
        ActionOutcome::Unchanged { seq: 4 }
    ));
    assert_eq!(report.status, OperationStatus::Partial);
    assert!(exists(&old.join("keep")));
}

#[cfg(unix)]
#[test]
fn symlink_source_is_never_moved() {
    let w = World::new();
    let plan = w.plan();
    let a = w.root.join("a.txt");
    let target = w.base.join("secret");
    fs::write(&target, b"alpha").unwrap();
    fs::remove_file(&a).unwrap();
    std::os::unix::fs::symlink(&target, &a).unwrap();
    let mut s = w.session(&RealFs);
    let err = run(
        &w,
        &RealFs,
        &mut s,
        &plan,
        &NoProgress,
        &CancelToken::default(),
    )
    .unwrap_err();
    assert!(
        matches!(&err, ApplyError::StalePlan { path } if *path == a),
        "{err:?}"
    );
    assert!(fs::symlink_metadata(&a).unwrap().file_type().is_symlink());
}

struct CancelAfterFirst<'a>(&'a CancelToken);
impl ProgressSink for CancelAfterFirst<'_> {
    fn on_event(&self, event: Event<'_>) {
        if matches!(event, Event::ActionFinished { .. }) {
            self.0.cancel();
        }
    }
}

#[test]
fn cancel_stops_after_the_current_action() {
    let w = World::new();
    let mut s = w.session(&RealFs);
    let cancel = CancelToken::default();
    let report = run(
        &w,
        &RealFs,
        &mut s,
        &w.plan(),
        &CancelAfterFirst(&cancel),
        &cancel,
    )
    .unwrap();
    assert_eq!(report.status, OperationStatus::Cancelled);
    assert_eq!(report.outcomes.len(), 1);
    assert!(exists(&w.sorted));
    assert!(exists(&w.root.join("a.txt")));
}
