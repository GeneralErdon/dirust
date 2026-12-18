//! Shared helpers for integration tests.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

pub mod media;

use std::fs;
use std::path::{Path, PathBuf};

use dirust_core::execute::{ApplyContext, ApplyError, ApplyReport, apply};
use dirust_core::fsops::{FileSystem, RealFs};
use dirust_core::paths::{AppDirs, ProtectedPaths};
use dirust_core::plan::{Action, OperationKind, PLAN_FORMAT_VERSION, Plan};
use dirust_core::progress::{CancelToken, NoProgress, ProgressSink};
use dirust_core::session::Session;

/// A temp tree `root/{a.txt,b.jpg}` organized into `root/sorted`.
pub struct World {
    pub _dir: tempfile::TempDir,
    pub base: PathBuf,
    pub root: PathBuf,
    pub sorted: PathBuf,
    pub protected: ProtectedPaths,
}

impl World {
    pub fn new() -> World {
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

    pub fn lock_path(&self) -> PathBuf {
        self.base.join("data/apply.lock")
    }

    pub fn journal_path(&self) -> PathBuf {
        self.base.join("data/journal.db")
    }

    pub fn session(&self, fs: &dyn FileSystem) -> Session {
        Session::open_at(&self.lock_path(), &self.journal_path(), fs).unwrap()
    }

    pub fn mv(&self, name: &str) -> Action {
        let from = self.root.join(name);
        let stamp = RealFs.entry(&from).unwrap().1;
        Action::Move {
            from,
            to: self.sorted.join(name),
            stamp,
            pinned: false,
        }
    }

    pub fn plan(&self) -> Plan {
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

    pub fn run_with(
        &self,
        fs: &dyn FileSystem,
        session: &mut Session,
        plan: &Plan,
        progress: &dyn ProgressSink,
        cancel: &CancelToken,
    ) -> Result<ApplyReport, ApplyError> {
        apply(
            plan,
            ApplyContext {
                fs,
                session,
                protected: &self.protected,
                progress,
                cancel,
            },
        )
    }

    /// Build the undo plan for the latest operation and apply it.
    pub fn undo_latest(&self, session: &mut Session) -> Result<ApplyReport, ApplyError> {
        let plan = dirust_core::undo::build_undo_plan(session.journal(), None).unwrap();
        self.run(session, &plan)
    }

    pub fn run(&self, session: &mut Session, plan: &Plan) -> Result<ApplyReport, ApplyError> {
        self.run_with(&RealFs, session, plan, &NoProgress, &CancelToken::default())
    }
}

pub fn exists(p: &Path) -> bool {
    p.symlink_metadata().is_ok()
}

/// (relative path, content or None for dirs, mtime_ns) of everything under `root`, sorted.
pub fn snapshot(root: &Path) -> Vec<(PathBuf, Option<Vec<u8>>, i64)> {
    fn walk(base: &Path, dir: &Path, out: &mut Vec<(PathBuf, Option<Vec<u8>>, i64)>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let rel = path.strip_prefix(base).unwrap().to_path_buf();
            let (kind, stamp) = RealFs.entry(&path).unwrap();
            if kind == dirust_core::fsops::EntryKind::Dir {
                out.push((rel, None, 0));
                walk(base, &path, out);
            } else {
                out.push((rel, Some(fs::read(&path).unwrap()), stamp.mtime_ns));
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out.sort();
    out
}

/// Set a file's mtime to one hour ago, so `min_age` never flags it.
pub fn touch_old(path: &Path) {
    let when = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(when)
        .unwrap();
}

/// Write `content` to `path` (creating parents) and age it with [`touch_old`].
pub fn old_file(path: &Path, content: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
    touch_old(path);
}
