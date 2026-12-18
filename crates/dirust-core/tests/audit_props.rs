#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Auditor property tests (Task 11): random trees + random organize plans.
//!
//! - `apply_never_loses_a_file`: with random `FaultyFs` faults and journal
//!   failures, no content present before apply is ever missing afterwards
//!   (duplicates are tolerated, corrupt/partial copies are not), and after the
//!   next session's reconcile no temp file or pending row is left.
//! - `apply_then_undo_is_identity`: without faults, apply + undo restores the
//!   exact tree (paths, kinds, bytes, file mtimes).
//! - `targets_never_escape_dest`: any plan accepted by `validate`, however
//!   hostile its paths, has every target inside `dest` (text and real path)
//!   and every source inside the root.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use dirust_core::execute::validate::validate;
use dirust_core::execute::{ApplyContext, ApplyError, ApplyReport, apply};
use dirust_core::fsops::faulty::{Fault, FaultyFs, FsOp};
use dirust_core::fsops::{FileSystem, RealFs};
use dirust_core::journal::{ActionStatus, Journal};
use dirust_core::paths::{AppDirs, ProtectedPaths};
use dirust_core::plan::{
    Action, OperationKind, PLAN_FORMAT_VERSION, Plan, TEMP_PREFIX, temp_name_for,
};
use dirust_core::progress::{CancelToken, NoProgress};
use dirust_core::session::Session;
use dirust_core::undo::build_undo_plan;
use proptest::prelude::*;

// ---------------------------------------------------------------- fixture

struct Fx {
    _tmp: tempfile::TempDir,
    base: PathBuf,
    root: PathBuf,
    dest: PathBuf,
    protected: ProtectedPaths,
}

impl Fx {
    /// `dest_mode`: 0 = dest is the root, 1 = `root/sorted`, 2 = sibling `base/dest`.
    fn new(dest_mode: u8) -> Fx {
        let tmp = tempfile::tempdir().unwrap();
        let base = RealFs.canonicalize(tmp.path()).unwrap();
        let root = base.join("root");
        fs::create_dir(&root).unwrap();
        let dest = match dest_mode % 3 {
            0 => root.clone(),
            1 => root.join("sorted"),
            _ => base.join("dest"),
        };
        let app = AppDirs {
            config_dir: base.join("cfg"),
            data_dir: base.join("data"),
        };
        let protected = ProtectedPaths::new(&base.join("home"), &app);
        Fx {
            _tmp: tmp,
            base,
            root,
            dest,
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

    /// Directories whose content the properties look at (never the data dir).
    fn scanned(&self) -> Vec<PathBuf> {
        let mut out = vec![self.root.clone()];
        if !self.dest.starts_with(&self.root) {
            out.push(self.dest.clone());
        }
        out
    }

    fn apply(
        &self,
        fs: &dyn FileSystem,
        session: &mut Session,
        plan: &Plan,
    ) -> Result<ApplyReport, ApplyError> {
        apply(
            plan,
            ApplyContext {
                fs,
                session,
                protected: &self.protected,
                progress: &NoProgress,
                cancel: &CancelToken::default(),
            },
        )
    }
}

// ---------------------------------------------------------------- tree helpers

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Node {
    Dir,
    File { hash: [u8; 32], mtime_ns: i64 },
    Symlink(PathBuf),
    Other,
}

type Snapshot = BTreeMap<PathBuf, Node>;

fn snapshot_into(base: &Path, dir: &Path, out: &mut Snapshot) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries {
        let path = entry.unwrap().path();
        let rel = path.strip_prefix(base).unwrap().to_path_buf();
        let meta = fs::symlink_metadata(&path).unwrap();
        let ft = meta.file_type();
        if ft.is_symlink() {
            out.insert(rel, Node::Symlink(fs::read_link(&path).unwrap()));
        } else if ft.is_dir() {
            out.insert(rel, Node::Dir);
            snapshot_into(base, &path, out);
        } else if ft.is_file() {
            let stamp = RealFs.entry(&path).unwrap().1;
            let hash = *blake3::hash(&fs::read(&path).unwrap()).as_bytes();
            out.insert(
                rel,
                Node::File {
                    hash,
                    mtime_ns: stamp.mtime_ns,
                },
            );
        } else {
            out.insert(rel, Node::Other);
        }
    }
}

fn snapshot(fx: &Fx) -> Snapshot {
    let mut out = Snapshot::new();
    for dir in fx.scanned() {
        if dir.exists() {
            out.insert(dir.strip_prefix(&fx.base).unwrap().to_path_buf(), Node::Dir);
        }
        snapshot_into(&fx.base, &dir, &mut out);
    }
    out
}

fn hash_multiset(snap: &Snapshot) -> BTreeMap<[u8; 32], usize> {
    let mut out = BTreeMap::new();
    for node in snap.values() {
        if let Node::File { hash, .. } = node {
            *out.entry(*hash).or_insert(0) += 1;
        }
    }
    out
}

fn temp_files(snap: &Snapshot) -> Vec<PathBuf> {
    snap.keys()
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(TEMP_PREFIX))
        })
        .cloned()
        .collect()
}

/// Regular files and directories under `dir` (no symlink following).
fn walk(dir: &Path, files: &mut Vec<PathBuf>, dirs: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries {
        let path = entry.unwrap().path();
        let ft = fs::symlink_metadata(&path).unwrap().file_type();
        if ft.is_dir() {
            dirs.push(path.clone());
            walk(&path, files, dirs);
        } else if ft.is_file() {
            files.push(path);
        }
    }
}

/// Case-folded identity on case-insensitive platforms (same rule as dirust).
fn key(path: &Path) -> String {
    let text = path.to_string_lossy().into_owned();
    if cfg!(any(windows, target_os = "macos")) {
        text.to_lowercase()
    } else {
        text
    }
}

fn within(child: &Path, parent: &Path) -> bool {
    let (c, p) = (key(child), key(parent));
    Path::new(&c).starts_with(Path::new(&p))
}

// ---------------------------------------------------------------- strategies

fn valid_name(name: &str) -> bool {
    if name.is_empty() || name == "." || name == ".." || name.len() > 255 {
        return false;
    }
    if name.contains('/') || name.contains('\0') || name.starts_with(TEMP_PREFIX) {
        return false;
    }
    if cfg!(windows) {
        const BAD: &[char] = &['<', '>', ':', '"', '\\', '|', '?', '*'];
        if name.chars().any(|c| BAD.contains(&c) || c.is_control()) {
            return false;
        }
        if name.ends_with('.') || name.ends_with(' ') {
            return false;
        }
        let stem = name.split('.').next().unwrap_or("").trim().to_uppercase();
        const RESERVED: &[&str] = &["CON", "PRN", "AUX", "NUL"];
        if RESERVED.contains(&stem.as_str())
            || ((stem.starts_with("COM") || stem.starts_with("LPT")) && stem.len() == 4)
        {
            return false;
        }
    }
    true
}

fn name_strategy() -> impl Strategy<Value = String> {
    prop_oneof![
        4 => "[a-zA-Z0-9_]{1,10}(\\.[a-z]{1,4})?",
        1 => Just("caf\u{e9}.txt".to_owned()),          // NFC
        1 => Just("cafe\u{301}.txt".to_owned()),        // NFD
        1 => "-[a-z]{1,8}",                             // leading dash
        1 => "-rf( [a-z]{1,4})?",
        1 => " ?[a-z]{1,6} [a-z]{1,6} ?",               // spaces
        1 => "[a-z]{1,6}\\.{1,2}",                      // trailing dots (filtered on Windows)
        1 => "[a-z]{200,255}",                          // long names up to 255 bytes
        1 => "[\u{e0}-\u{ff}]{60,127}",                 // 2-byte chars, up to 254 bytes
        1 => "\\PC{1,16}",                              // arbitrary printable Unicode
        1 => Just("\u{1f4c1} \u{5e9}\u{5dc}\u{5d5}\u{5dd}\u{200f}.pdf".to_owned()), // emoji + RTL
        1 => Just("[x]{y}*?%#.txt".to_owned()),         // glob/URI-ish
    ]
    .prop_filter("valid file name", |n| valid_name(n))
}

const DIR_POOL: &[&str] = &[
    "Docs",
    "docs",
    "Images",
    "2024",
    "-x",
    "a b",
    "\u{fc}n\u{ef}",
    "\u{65e5}\u{672c}",
    "dots..",
    "sorted",
];

fn dir_pool(i: usize) -> &'static str {
    let name = DIR_POOL[i % DIR_POOL.len()];
    if cfg!(windows) && name.ends_with('.') {
        "dots"
    } else {
        name
    }
}

#[derive(Debug, Clone)]
struct FileSpec {
    dirs: Vec<usize>,
    name: String,
    content: Vec<u8>,
    mtime_s: Option<i64>,
}

fn file_spec() -> impl Strategy<Value = FileSpec> {
    (
        prop::collection::vec(0usize..DIR_POOL.len(), 0..3),
        name_strategy(),
        prop::collection::vec(any::<u8>(), 0..48),
        prop::option::of(-2_000_000_000i64..2_000_000_000),
    )
        .prop_map(|(dirs, name, content, mtime_s)| FileSpec {
            dirs,
            name,
            content,
            mtime_s,
        })
}

#[derive(Debug, Clone)]
struct MoveChoice {
    pick: bool,
    dirs: Vec<usize>,
}

fn move_choice() -> impl Strategy<Value = MoveChoice> {
    (
        prop::bool::weighted(0.8),
        prop::collection::vec(0usize..DIR_POOL.len(), 0..3),
    )
        .prop_map(|(pick, dirs)| MoveChoice { pick, dirs })
}

/// Create the tree; entries the OS refuses (name clash, invalid name…) are skipped.
fn build_tree(fx: &Fx, specs: &[FileSpec]) {
    for spec in specs {
        let mut dir = fx.root.clone();
        for &d in &spec.dirs {
            dir.push(dir_pool(d));
        }
        if fs::create_dir_all(&dir).is_err() {
            continue;
        }
        let path = dir.join(&spec.name);
        let Ok(mut file) = fs::File::options().write(true).create_new(true).open(&path) else {
            continue;
        };
        use std::io::Write;
        if file.write_all(&spec.content).is_err() {
            continue;
        }
        if let Some(s) = spec.mtime_s {
            let t = if s >= 0 {
                UNIX_EPOCH + Duration::from_secs(s.unsigned_abs())
            } else {
                UNIX_EPOCH - Duration::from_secs(s.unsigned_abs())
            };
            let _ = file.set_modified(t);
        }
    }
}

/// A plan an organize run could have produced: CreateDir (parents first),
/// moves, then RemoveEmptyDir for source dirs left empty (deepest first).
fn build_plan(fx: &Fx, choices: &[MoveChoice], remove_empty: bool) -> Plan {
    let mut files = Vec::new();
    let mut src_dirs = Vec::new();
    walk(&fx.root, &mut files, &mut src_dirs);
    files.sort();

    let mut actions = Vec::new();
    let mut created: Vec<PathBuf> = Vec::new();
    let mut created_keys = BTreeSet::new();
    let mut moves = Vec::new();
    let mut target_keys = BTreeSet::new();
    let mut moved_keys = BTreeSet::new();

    let mut ensure_dir = |dir: &Path, created: &mut Vec<PathBuf>| {
        let mut chain: Vec<PathBuf> = dir
            .ancestors()
            .take_while(|a| a.starts_with(&fx.dest))
            .map(Path::to_path_buf)
            .collect();
        chain.reverse();
        for d in chain {
            if created_keys.insert(key(&d)) {
                created.push(d);
            }
        }
    };

    for (file, choice) in files.iter().zip(choices) {
        if !choice.pick || file.starts_with(&fx.dest) && fx.dest != fx.root {
            continue;
        }
        let mut dir = fx.dest.clone();
        for &d in &choice.dirs {
            dir.push(dir_pool(d));
        }
        // A folder chain through an existing non-directory (e.g. a file named
        // like a pool dir when dest == root) makes the plan invalid by
        // construction: validation rightly refuses it. Don't generate it.
        let blocked = dir
            .ancestors()
            .take_while(|a| a.starts_with(&fx.dest))
            .any(|a| fs::symlink_metadata(a).is_ok_and(|m| !m.is_dir()));
        if blocked {
            continue;
        }
        let to = dir.join(file.file_name().unwrap());
        if key(&to) == key(file) || !target_keys.insert(key(&to)) {
            continue;
        }
        ensure_dir(&dir, &mut created);
        let stamp = RealFs.entry(file).unwrap().1;
        moved_keys.insert(key(file));
        moves.push(Action::Move {
            from: file.clone(),
            to,
            stamp,
            pinned: false,
        });
    }
    for path in &created {
        actions.push(Action::CreateDir { path: path.clone() });
    }
    actions.extend(moves.iter().cloned());

    if remove_empty {
        let targets: Vec<&Path> = moves
            .iter()
            .filter_map(|m| match m {
                Action::Move { to, .. } => Some(to.as_path()),
                _ => None,
            })
            .collect();
        let mut removable: Vec<&PathBuf> = src_dirs
            .iter()
            .filter(|d| {
                **d != fx.dest
                    && !fx.dest.starts_with(d)
                    && !targets.iter().any(|t| within(t, d))
                    && !created.iter().any(|c| within(c, d))
                    && files
                        .iter()
                        .filter(|f| f.starts_with(d))
                        .all(|f| moved_keys.contains(&key(f)))
            })
            .collect();
        removable.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
        for d in removable {
            actions.push(Action::RemoveEmptyDir { path: d.clone() });
        }
    }

    Plan {
        format_version: PLAN_FORMAT_VERSION,
        kind: OperationKind::Organize,
        roots: vec![fx.root.clone()],
        dest: Some(fx.dest.clone()),
        undo_of: None,
        actions,
    }
}

// ---------------------------------------------------------------- faults

#[derive(Debug, Clone)]
enum FaultSpec {
    CrossDevice(usize),
    Corrupt,
    Fail {
        op: u8,
        which: u8,
        idx: usize,
        kind: u8,
    },
    JournalAfter(usize),
}

fn fault_spec() -> impl Strategy<Value = FaultSpec> {
    prop_oneof![
        3 => any::<usize>().prop_map(FaultSpec::CrossDevice),
        1 => Just(FaultSpec::Corrupt),
        4 => (0u8..9, 0u8..6, any::<usize>(), 0u8..7)
            .prop_map(|(op, which, idx, kind)| FaultSpec::Fail { op, which, idx, kind }),
        1 => (0usize..40).prop_map(FaultSpec::JournalAfter),
    ]
}

const OPS: [FsOp; 9] = [
    FsOp::Entry,
    FsOp::CreateDir,
    FsOp::Rename,
    FsOp::Copy,
    FsOp::Hash,
    FsOp::RemoveFile,
    FsOp::RemoveDir,
    FsOp::SyncDir,
    FsOp::Canonicalize,
];

const KINDS: [io::ErrorKind; 7] = [
    io::ErrorKind::PermissionDenied,
    io::ErrorKind::Other,
    io::ErrorKind::StorageFull,
    io::ErrorKind::NotFound,
    io::ErrorKind::AlreadyExists,
    io::ErrorKind::Interrupted,
    io::ErrorKind::DirectoryNotEmpty,
];

/// Inject the faults into `fs`; returns the journal write budget, if any.
fn inject(fs: &FaultyFs<RealFs>, plan: &Plan, specs: &[FaultSpec]) -> Option<usize> {
    let mut moves = Vec::new();
    let mut creates = Vec::new();
    let mut removes = Vec::new();
    for (seq, action) in plan.actions.iter().enumerate() {
        match action {
            Action::Move { from, to, .. } => moves.push((seq, from.clone(), to.clone())),
            Action::CreateDir { path } => creates.push(path.clone()),
            Action::RemoveEmptyDir { path } => removes.push(path.clone()),
            _ => {}
        }
    }
    let mut journal_budget = None;
    for spec in specs {
        match *spec {
            FaultSpec::CrossDevice(i) if !moves.is_empty() => {
                let (_, from, _) = &moves[i % moves.len()];
                fs.inject(Fault::RenameCrossesDevices { from: from.clone() });
            }
            FaultSpec::Corrupt => fs.inject(Fault::CorruptCopy),
            FaultSpec::JournalAfter(n) => journal_budget = Some(n),
            FaultSpec::Fail {
                op,
                which,
                idx,
                kind,
            } => {
                let op = OPS[usize::from(op) % OPS.len()];
                let path = match which {
                    0..=3 if !moves.is_empty() => {
                        let (seq, from, to) = &moves[idx % moves.len()];
                        match which {
                            0 => from.clone(),
                            1 => to.clone(),
                            2 => to.parent().unwrap().to_path_buf(),
                            _ => {
                                // Never fail the cleanup of our own temp file:
                                // that would legitimately leave it behind.
                                if op == FsOp::RemoveFile {
                                    continue;
                                }
                                let seq = u32::try_from(*seq).unwrap();
                                to.parent().unwrap().join(temp_name_for(1, seq))
                            }
                        }
                    }
                    4 if !creates.is_empty() => creates[idx % creates.len()].clone(),
                    5 if !removes.is_empty() => removes[idx % removes.len()].clone(),
                    _ => continue,
                };
                fs.inject(Fault::FailOp {
                    op,
                    path,
                    kind: KINDS[usize::from(kind) % KINDS.len()],
                });
            }
            FaultSpec::CrossDevice(_) => {}
        }
    }
    journal_budget
}

fn assert_nothing_lost(before: &Snapshot, after: &Snapshot, stage: &str, plan: &Plan) {
    let (b, a) = (hash_multiset(before), hash_multiset(after));
    for (hash, count) in &b {
        let now = a.get(hash).copied().unwrap_or(0);
        assert!(
            now >= *count,
            "{stage}: content {} had {count} cop(ies) before, {now} after\nplan: {plan:#?}\nbefore: {before:#?}\nafter: {after:#?}",
            blake3::Hash::from_bytes(*hash).to_hex()
        );
    }
    for hash in a.keys() {
        assert!(
            b.contains_key(hash),
            "{stage}: new content appeared (corrupt or partial copy left behind)\nplan: {plan:#?}\nafter: {after:#?}"
        );
    }
}

// ---------------------------------------------------------------- properties

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn apply_never_loses_a_file(
        dest_mode in 0u8..3,
        specs in prop::collection::vec(file_spec(), 1..10),
        choices in prop::collection::vec(move_choice(), 10),
        remove_empty in any::<bool>(),
        faults in prop::collection::vec(fault_spec(), 0..5),
    ) {
        let fx = Fx::new(dest_mode);
        build_tree(&fx, &specs);
        let plan = build_plan(&fx, &choices, remove_empty);
        let before = snapshot(&fx);

        {
            let faulty = FaultyFs::new(RealFs);
            let mut session = fx.session(&faulty);
            let budget = inject(&faulty, &plan, &faults);
            if let Some(n) = budget {
                session.journal_mut().fail_writes_after(n);
            }
            let _ = fx.apply(&faulty, &mut session, &plan);
        }
        let after_apply = snapshot(&fx);
        assert_nothing_lost(&before, &after_apply, "after apply", &plan);

        // Next run: reconcile with the real filesystem.
        let session = fx.session(&RealFs);
        let after_reconcile = snapshot(&fx);
        assert_nothing_lost(&before, &after_reconcile, "after reconcile", &plan);
        let temps = temp_files(&after_reconcile);
        prop_assert!(temps.is_empty(), "temp files left after reconcile: {temps:?}");
        let pending = session.journal().pending_actions().unwrap();
        prop_assert!(pending.is_empty(), "pending rows after reconcile: {pending:?}");
    }

    #[test]
    fn apply_then_undo_is_identity(
        dest_mode in 0u8..3,
        specs in prop::collection::vec(file_spec(), 1..10),
        choices in prop::collection::vec(move_choice(), 10),
        remove_empty in any::<bool>(),
    ) {
        let fx = Fx::new(dest_mode);
        build_tree(&fx, &specs);
        let plan = build_plan(&fx, &choices, remove_empty);
        let before = snapshot(&fx);

        let mut session = fx.session(&RealFs);
        let report = fx
            .apply(&RealFs, &mut session, &plan)
            .unwrap_or_else(|e| panic!("valid plan refused: {e:?}\n{plan:#?}"));
        let any_done = session
            .journal()
            .actions(report.operation)
            .unwrap()
            .iter()
            .any(|r| r.status == ActionStatus::Done);
        if any_done {
            let undo = build_undo_plan(session.journal(), None).unwrap();
            prop_assert_eq!(undo.undo_of, Some(report.operation.0));
            let undo_report = fx
                .apply(&RealFs, &mut session, &undo)
                .unwrap_or_else(|e| panic!("undo plan refused: {e:?}\n{undo:#?}"));
            let record = session.journal().operation(report.operation).unwrap().unwrap();
            prop_assert_eq!(record.undone_by, Some(undo_report.operation),
                "undo report: {:?}", undo_report);
        }
        let after = snapshot(&fx);
        prop_assert_eq!(before, after, "plan: {:#?}", plan);
    }
}

// ---------------------------------------------------------------- escape property

struct Hostile {
    fx: Fx,
    outside: PathBuf,
    data: PathBuf,
    files: Vec<PathBuf>,
}

fn hostile_world() -> Hostile {
    let fx = Fx::new(2);
    let outside = fx.base.join("outside");
    fs::create_dir_all(outside.join("deep")).unwrap();
    fs::create_dir_all(fx.dest.join("sub")).unwrap();
    fs::create_dir_all(fx.root.join("in")).unwrap();
    let data = fx.base.join("data");
    fs::create_dir_all(&data).unwrap();
    let mut files = Vec::new();
    for rel in ["a.txt", "in/b.txt", "-rf", "x y.pdf"] {
        let p = fx.root.join(rel);
        fs::write(&p, rel.as_bytes()).unwrap();
        files.push(p);
    }
    fs::write(outside.join("o.txt"), b"outside").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        symlink(&outside, fx.dest.join("linkout")).unwrap();
        symlink(&outside, fx.root.join("linkout")).unwrap();
        symlink(&data, fx.dest.join("linkdata")).unwrap();
        symlink("/etc", fx.dest.join("linketc")).unwrap();
        symlink(fx.dest.join("loop"), fx.dest.join("loop")).unwrap();
        symlink(fx.base.join("dangling-target"), fx.dest.join("dangling")).unwrap();
        symlink(outside.join("o.txt"), fx.root.join("lnfile")).unwrap();
        symlink(&fx.root, fx.dest.join("linkroot")).unwrap();
    }
    Hostile {
        fx,
        outside,
        data,
        files,
    }
}

const SEGMENTS: &[&str] = &[
    "a", "..", ".", "", "sub", "linkout", "linkdata", "linketc", "loop", "dangling", "linkroot",
    "x y", "-rf", "\u{c4}", "..\\..", "new", "deep",
];

const BENIGN: &[&str] = &["a", "sub", "new", "x y", "-rf", "\u{c4}", "deep"];

fn hostile_path(h: &Hostile, prefix: u8, segs: &[usize], root_biased: bool) -> PathBuf {
    let tmp = std::env::temp_dir();
    let p: PathBuf = match prefix % 14 {
        0..=6 if root_biased => h.fx.root.clone(),
        0..=6 => h.fx.dest.clone(),
        7 | 8 => h.fx.root.clone(),
        9 => h.fx.base.clone(),
        10 => h.outside.clone(),
        11 => h.data.clone(),
        12 => tmp,
        _ => PathBuf::from(if cfg!(windows) { "C:\\Windows" } else { "/etc" }),
    };
    let mut text = p.into_os_string().into_string().unwrap();
    for &s in segs {
        text.push('/');
        // Half of the segments are benign, so that plenty of plans validate.
        let seg = if s % 2 == 0 {
            BENIGN[(s / 2) % BENIGN.len()]
        } else {
            SEGMENTS[(s / 2) % SEGMENTS.len()]
        };
        text.push_str(seg);
    }
    PathBuf::from(text)
}

/// Nearest existing ancestor canonicalized, missing tail re-appended
/// (final component literal, as the executor never follows it).
fn real_parent_form(path: &Path) -> Option<PathBuf> {
    let parent = path.parent()?;
    let name = path.file_name()?;
    let mut existing = parent;
    let mut tail = Vec::new();
    loop {
        match fs::canonicalize(existing) {
            Ok(mut real) => {
                for t in tail.iter().rev() {
                    real.push(t);
                }
                real.push(name);
                return Some(real);
            }
            Err(_) => {
                tail.push(existing.file_name()?);
                existing = existing.parent()?;
            }
        }
    }
}

#[derive(Debug, Clone)]
enum HostileAction {
    Create {
        prefix: u8,
        segs: Vec<usize>,
    },
    Move {
        from: usize,
        prefix: u8,
        segs: Vec<usize>,
    },
    MoveFrom {
        fprefix: u8,
        fsegs: Vec<usize>,
        prefix: u8,
        segs: Vec<usize>,
    },
    Remove {
        prefix: u8,
        segs: Vec<usize>,
    },
}

fn hostile_action() -> impl Strategy<Value = HostileAction> {
    let segs = || prop::collection::vec(0usize..64, 0..4);
    prop_oneof![
        (any::<u8>(), segs()).prop_map(|(prefix, segs)| HostileAction::Create { prefix, segs }),
        (0usize..4, any::<u8>(), segs()).prop_map(|(from, prefix, segs)| HostileAction::Move {
            from,
            prefix,
            segs
        }),
        (any::<u8>(), segs(), any::<u8>(), segs()).prop_map(|(fprefix, fsegs, prefix, segs)| {
            HostileAction::MoveFrom {
                fprefix,
                fsegs,
                prefix,
                segs,
            }
        }),
        (any::<u8>(), segs()).prop_map(|(prefix, segs)| HostileAction::Remove { prefix, segs }),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn targets_never_escape_dest(
        actions in prop::collection::vec(hostile_action(), 1..5),
        name_suffix in "[a-z]{1,4}",
    ) {
        let h = hostile_world();
        let stamp_of = |p: &Path| RealFs.entry(p).map(|e| e.1).unwrap_or(dirust_core::plan::FileStamp { size: 0, mtime_ns: 0 });
        let mut plan_actions = Vec::new();
        for a in &actions {
            plan_actions.push(match a {
                HostileAction::Create { prefix, segs } => Action::CreateDir {
                    path: hostile_path(&h, *prefix, segs, false),
                },
                HostileAction::Move { from, prefix, segs } => {
                    let from = h.files[*from % h.files.len()].clone();
                    let to = hostile_path(&h, *prefix, segs, false).join(format!("t-{name_suffix}"));
                    Action::Move { stamp: stamp_of(&from), from, to, pinned: false }
                }
                HostileAction::MoveFrom { fprefix, fsegs, prefix, segs } => {
                    let from = hostile_path(&h, *fprefix, fsegs, true);
                    let to = hostile_path(&h, *prefix, segs, false).join(format!("u-{name_suffix}"));
                    Action::Move { stamp: stamp_of(&from), from, to, pinned: false }
                }
                HostileAction::Remove { prefix, segs } => Action::RemoveEmptyDir {
                    path: hostile_path(&h, *prefix, segs, true),
                },
            });
        }
        let plan = Plan {
            format_version: PLAN_FORMAT_VERSION,
            kind: OperationKind::Organize,
            roots: vec![h.fx.root.clone()],
            dest: Some(h.fx.dest.clone()),
            undo_of: None,
            actions: plan_actions,
        };
        let journal = Journal::open_in_memory().unwrap();
        if validate(&plan, &h.fx.protected, &journal, &RealFs).is_err() {
            return Ok(());
        }
        let real_dest = fs::canonicalize(&h.fx.dest).unwrap();
        let real_root = fs::canonicalize(&h.fx.root).unwrap();
        let real_data = fs::canonicalize(&h.data).unwrap();
        let check_in = |p: &Path, text_c: &Path, real_c: &Path, what: &str| {
            assert!(within(p, text_c), "{what} {p:?} accepted outside {text_c:?}\n{plan:#?}");
            assert!(!p.components().any(|c| matches!(c, std::path::Component::ParentDir | std::path::Component::CurDir)), "{what} {p:?} has dot segments\n{plan:#?}");
            let real = real_parent_form(p).expect("resolvable");
            assert!(within(&real, real_c), "{what} {p:?} resolves to {real:?}, outside {real_c:?}\n{plan:#?}");
            assert!(!within(&real, &real_data), "{what} {p:?} resolves into the data dir\n{plan:#?}");
        };
        for action in &plan.actions {
            match action {
                Action::CreateDir { path } => check_in(path, &h.fx.dest, &real_dest, "created dir"),
                Action::Move { from, to, .. } => {
                    check_in(to, &h.fx.dest, &real_dest, "target");
                    check_in(from, &h.fx.root, &real_root, "source");
                }
                Action::RemoveEmptyDir { path } => {
                    check_in(path, &h.fx.root, &real_root, "removed dir");
                    prop_assert!(key(path) != key(&h.fx.root), "root itself removed");
                }
                _ => {}
            }
        }
    }
}
