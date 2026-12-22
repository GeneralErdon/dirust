#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::fs;
use std::path::{Path, PathBuf};

use common::World;
use dirust_core::execute::ApplyError;
use dirust_core::fsops::{FileSystem, RealFs};
use dirust_core::journal::Journal;
use dirust_core::plan::{Action, FileStamp, OperationKind, PLAN_FORMAT_VERSION, Plan};

const V1_SQL: &str = "
CREATE TABLE operations (
    id INTEGER PRIMARY KEY, kind TEXT NOT NULL, created_at_ns INTEGER NOT NULL,
    status TEXT NOT NULL, roots_json TEXT NOT NULL, dest_json TEXT,
    undo_of INTEGER REFERENCES operations(id), undone_by INTEGER REFERENCES operations(id)
);
CREATE TABLE actions (
    id INTEGER PRIMARY KEY, operation_id INTEGER NOT NULL REFERENCES operations(id),
    seq INTEGER NOT NULL, action_json TEXT NOT NULL, status TEXT NOT NULL,
    after_size INTEGER, after_mtime_ns INTEGER, reason TEXT, UNIQUE(operation_id, seq)
);
CREATE INDEX actions_status ON actions(status);
CREATE INDEX operations_undo_of ON operations(undo_of);
PRAGMA user_version = 1;
";

fn write_v1(path: &Path) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let conn = rusqlite::Connection::open(path).unwrap();
    conn.execute_batch(V1_SQL).unwrap();
}

fn stamp(p: &Path) -> FileStamp {
    RealFs.entry(p).unwrap().1
}

fn pinned_move(w: &World, name: &str) -> Action {
    let mut a = w.mv(name);
    if let Action::Move { pinned, .. } = &mut a {
        *pinned = true;
    }
    a
}

fn plan(w: &World, actions: Vec<Action>) -> Plan {
    Plan {
        format_version: PLAN_FORMAT_VERSION,
        kind: OperationKind::Organize,
        roots: vec![w.root.clone()],
        dest: Some(w.root.clone()),
        undo_of: None,
        actions,
    }
}

fn pin_paths(j: &Journal) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = j
        .pins()
        .unwrap()
        .iter()
        .map(|(p, _)| p.to_path_buf())
        .collect();
    v.sort();
    v
}

#[test]
fn v1_journal_migrates_to_v2() {
    let w = World::new();
    write_v1(&w.journal_path());
    let j = Journal::open(&w.journal_path()).unwrap();
    assert_eq!(j.pins().unwrap().len(), 0);
}

#[test]
fn read_only_v1_has_no_pins() {
    let w = World::new();
    write_v1(&w.journal_path());
    let j = Journal::open_read_only(&w.journal_path()).unwrap().unwrap();
    assert_eq!(j.pins().unwrap().len(), 0);
}

#[test]
fn pinned_move_done_writes_pin() {
    let w = World::new();
    let mut j = Journal::open(&w.journal_path()).unwrap();
    let a = pinned_move(&w, "a.txt");
    let p = plan(&w, vec![a.clone()]);
    let op = j.begin_operation(&p).unwrap();
    let id = j.record_pending(op, 0, &a).unwrap();
    let after = FileStamp {
        size: 5,
        mtime_ns: 42,
    };
    j.mark_done(id, Some(after)).unwrap();
    let pins = j.pins().unwrap();
    assert_eq!(pins.len(), 1);
    assert!(pins.is_hand_placed(&w.sorted.join("a.txt"), after));
    assert!(!pins.is_hand_placed(
        &w.sorted.join("a.txt"),
        FileStamp {
            size: 5,
            mtime_ns: 43
        }
    ));
}

#[test]
fn unpinned_move_writes_nothing() {
    let w = World::new();
    let mut j = Journal::open(&w.journal_path()).unwrap();
    let a = w.mv("a.txt");
    let op = j.begin_operation(&plan(&w, vec![a.clone()])).unwrap();
    let id = j.record_pending(op, 0, &a).unwrap();
    j.mark_done(id, Some(stamp(&w.root.join("a.txt")))).unwrap();
    assert_eq!(j.pins().unwrap().len(), 0);
}

#[test]
fn undo_deletes_pins() {
    let w = World::new();
    let mut j = Journal::open(&w.journal_path()).unwrap();
    let a = pinned_move(&w, "a.txt");
    let op = j.begin_operation(&plan(&w, vec![a.clone()])).unwrap();
    let id = j.record_pending(op, 0, &a).unwrap();
    j.mark_done(id, Some(stamp(&w.root.join("a.txt")))).unwrap();
    let mut undo = plan(&w, vec![]);
    undo.kind = OperationKind::Undo;
    undo.undo_of = Some(op.0);
    let by = j.begin_operation(&undo).unwrap();
    j.set_undone_by(op, by).unwrap();
    assert_eq!(j.pins().unwrap().len(), 0);
}

#[test]
fn reconcile_done_writes_pin() {
    let w = World::new();
    let a = pinned_move(&w, "a.txt");
    {
        let mut j = Journal::open(&w.journal_path()).unwrap();
        let op = j.begin_operation(&plan(&w, vec![a.clone()])).unwrap();
        j.record_pending(op, 0, &a).unwrap();
    }
    // The move happened, then the process died before mark_done.
    fs::create_dir_all(&w.sorted).unwrap();
    fs::rename(w.root.join("a.txt"), w.sorted.join("a.txt")).unwrap();
    let session = w.session(&RealFs);
    assert_eq!(pin_paths(session.journal()), [w.sorted.join("a.txt")]);
}

#[test]
fn pin_action_executes_and_pins() {
    let w = World::new();
    let path = w.root.join("b.jpg");
    let p = plan(
        &w,
        vec![Action::Pin {
            path: path.clone(),
            stamp: stamp(&path),
        }],
    );
    let mut session = w.session(&RealFs);
    let report = w.run(&mut session, &p).unwrap();
    assert_eq!(report.outcomes.len(), 1);
    assert!(path.exists());
    assert_eq!(pin_paths(session.journal()), [path]);
}

#[test]
fn pin_action_with_changed_stamp_fails_validation() {
    let w = World::new();
    let path = w.root.join("b.jpg");
    let mut s = stamp(&path);
    s.size += 1;
    let p = plan(&w, vec![Action::Pin { path, stamp: s }]);
    let mut session = w.session(&RealFs);
    assert!(matches!(
        w.run(&mut session, &p),
        Err(ApplyError::StalePlan { .. })
    ));
    assert_eq!(session.journal().pins().unwrap().len(), 0);
}

#[test]
fn undo_of_pinned_op_leaves_no_pins() {
    let w = World::new();
    let p = Plan {
        dest: Some(w.sorted.clone()),
        actions: vec![
            Action::CreateDir {
                path: w.sorted.clone(),
            },
            pinned_move(&w, "a.txt"),
        ],
        ..plan(&w, vec![])
    };
    let mut session = w.session(&RealFs);
    w.run(&mut session, &p).unwrap();
    assert_eq!(pin_paths(session.journal()), [w.sorted.join("a.txt")]);
    w.undo_latest(&mut session).unwrap();
    assert!(w.root.join("a.txt").exists());
    assert_eq!(session.journal().pins().unwrap().len(), 0);
}

fn pinned_world() -> (World, Journal) {
    let w = World::new();
    let mut j = Journal::open(&w.journal_path()).unwrap();
    fs::create_dir_all(w.sorted.join("deep")).unwrap();
    for name in ["keep.txt", "edited.txt", "gone.txt"] {
        fs::write(w.sorted.join(name), name).unwrap();
    }
    fs::write(w.sorted.join("deep/lost.txt"), b"x").unwrap();
    let actions: Vec<Action> = ["keep.txt", "edited.txt", "gone.txt", "deep/lost.txt"]
        .iter()
        .map(|n| {
            let path = w.sorted.join(n);
            Action::Pin {
                stamp: stamp(&path),
                path,
            }
        })
        .collect();
    let op = j.begin_operation(&plan(&w, actions.clone())).unwrap();
    for (seq, a) in actions.iter().enumerate() {
        let id = j
            .record_pending(op, u32::try_from(seq).unwrap(), a)
            .unwrap();
        let Action::Pin { stamp, .. } = a else {
            unreachable!()
        };
        j.mark_done(id, Some(*stamp)).unwrap();
    }
    (w, j)
}

#[test]
fn prune_removes_changed_and_missing() {
    let (w, mut j) = pinned_world();
    fs::write(w.sorted.join("edited.txt"), b"a longer body").unwrap();
    fs::remove_file(w.sorted.join("gone.txt")).unwrap();
    let removed = j
        .prune_stale_pins(&RealFs, std::slice::from_ref(&w.root))
        .unwrap();
    assert_eq!(removed, 2);
    assert_eq!(
        pin_paths(&j),
        [w.sorted.join("deep/lost.txt"), w.sorted.join("keep.txt")]
    );
}

#[test]
fn prune_keeps_pins_when_parent_missing() {
    let (w, mut j) = pinned_world();
    fs::remove_dir_all(w.sorted.join("deep")).unwrap();
    assert_eq!(
        j.prune_stale_pins(&RealFs, std::slice::from_ref(&w.root))
            .unwrap(),
        0
    );
    assert_eq!(j.pins().unwrap().len(), 4);
}

#[test]
fn prune_only_under_given_roots() {
    let (w, mut j) = pinned_world();
    fs::remove_file(w.sorted.join("gone.txt")).unwrap();
    let elsewhere = w.base.join("elsewhere");
    assert_eq!(j.prune_stale_pins(&RealFs, &[elsewhere]).unwrap(), 0);
    assert_eq!(
        j.prune_stale_pins(&RealFs, std::slice::from_ref(&w.sorted))
            .unwrap(),
        1
    );
}

/// A preview after a crash, before any session reconciles, still sees the
/// placement the crash left pending.
#[test]
fn pending_pinned_action_counts_as_a_pin() {
    let w = World::new();
    let s = w.session(&RealFs);
    drop(s);
    let mut j = Journal::open(&w.journal_path()).unwrap();
    let a = w.root.join("a.txt");
    let stamp = RealFs.entry(&a).unwrap().1;
    let to = w.root.join("placed.txt");
    let action = Action::Move {
        from: a,
        to: to.clone(),
        stamp,
        pinned: true,
    };
    let mut plan = w.plan();
    plan.actions = vec![action.clone()];
    let op = j.begin_operation(&plan).unwrap();
    j.record_pending(op, 0, &action).unwrap();
    assert!(j.pins().unwrap().is_hand_placed(&to, stamp));
}

/// The cost is stale pins + later actions, not their product: the product
/// here (2 000 × 20 000) takes far longer than the bound.
#[test]
fn prune_does_not_multiply_pins_by_actions() {
    let w = World::new();
    let mut j = Journal::open(&w.journal_path()).unwrap();
    let op = j.begin_operation(&plan(&w, vec![])).unwrap();
    let later = j.begin_operation(&plan(&w, vec![])).unwrap();
    let path = |n: usize| {
        serde_json::to_string(&w.root.join(format!("gone{n}.txt")).to_string_lossy()).unwrap()
    };
    let conn = rusqlite::Connection::open(w.journal_path()).unwrap();
    conn.execute_batch("BEGIN").unwrap();
    for n in 0..2_000 {
        conn.execute(
            "INSERT INTO pins VALUES (?1, 1, 1, ?2)",
            rusqlite::params![path(n), op.0],
        )
        .unwrap();
    }
    for n in 0..20_000usize {
        // The first 10 pinned files were moved away later: kept.
        let from = path(if n < 10 { n } else { n + 10_000 });
        let json = format!(
            "{{\"op\":\"move\",\"from\":{from},\"to\":{},\"stamp\":{{\"size\":1,\"mtime_ns\":1}}}}",
            path(n + 100_000)
        );
        conn.execute(
            "INSERT INTO actions (operation_id, seq, action_json, status) VALUES (?1, ?2, ?3, 'done')",
            rusqlite::params![later.0, i64::try_from(n).unwrap(), json],
        )
        .unwrap();
    }
    conn.execute_batch("COMMIT").unwrap();
    let start = std::time::Instant::now();
    let removed = j
        .prune_stale_pins(&RealFs, std::slice::from_ref(&w.root))
        .unwrap();
    assert_eq!(removed, 1_990);
    let took = start.elapsed();
    assert!(took < std::time::Duration::from_secs(5), "{took:?}");
}
