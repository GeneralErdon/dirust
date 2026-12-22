#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Auditor: filesystem hostility (names, symlinks, permissions, vanishing
//! destinations, case-insensitive volumes, real cross-device moves).

use std::fs;
use std::path::{Path, PathBuf};

mod common;

use common::{World, exists, snapshot};
use dirust_core::execute::{ActionOutcome, ApplyError, ApplyReport, SkipReason};
use dirust_core::fsops::{FileSystem, RealFs};
use dirust_core::journal::OperationStatus;
use dirust_core::plan::{Action, OperationKind, PLAN_FORMAT_VERSION, Plan};
use dirust_core::progress::{CancelToken, NoProgress};
use dirust_core::session::Session;
use dirust_core::undo::build_undo_plan;

fn run(w: &World, s: &mut Session, plan: &Plan) -> Result<ApplyReport, ApplyError> {
    w.run_with(&RealFs, s, plan, &NoProgress, &CancelToken::default())
}

fn plan_of(w: &World, actions: Vec<Action>) -> Plan {
    Plan {
        format_version: PLAN_FORMAT_VERSION,
        kind: OperationKind::Organize,
        roots: vec![w.root.clone()],
        dest: Some(w.sorted.clone()),
        undo_of: None,
        actions,
    }
}

fn mv(from: &Path, to: &Path) -> Action {
    let stamp = RealFs.entry(from).unwrap().1;
    Action::Move {
        from: from.to_path_buf(),
        to: to.to_path_buf(),
        stamp,
        pinned: false,
    }
}

/// Apply, then undo; the tree under `root` must be identical to before.
fn apply_undo_identity(w: &World, plan: &Plan) -> ApplyReport {
    let before = snapshot(&w.root);
    let mut s = w.session(&RealFs);
    let report = run(w, &mut s, plan).unwrap();
    let undo = build_undo_plan(s.journal(), None).unwrap();
    let undo_report = run(w, &mut s, &undo).unwrap();
    assert_eq!(
        undo_report.status,
        OperationStatus::Completed,
        "{undo_report:?}"
    );
    assert_eq!(snapshot(&w.root), before);
    report
}

fn roundtrip(plan: &Plan) -> Plan {
    let back = Plan::from_json(&plan.to_json().unwrap()).unwrap();
    assert_eq!(&back, plan);
    back
}

#[cfg(unix)]
fn running_as_root(dir: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let probe = dir.join("root-probe");
    fs::write(&probe, b"x").unwrap();
    fs::set_permissions(&probe, fs::Permissions::from_mode(0o444)).unwrap();
    let writable = fs::OpenOptions::new().append(true).open(&probe).is_ok();
    fs::set_permissions(&probe, fs::Permissions::from_mode(0o644)).unwrap();
    fs::remove_file(&probe).unwrap();
    writable
}

// ------------------------------------------------------------ names

#[cfg(target_os = "linux")]
fn bytes_path(base: &Path, rel: &[u8]) -> PathBuf {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    base.join(OsStr::from_bytes(rel))
}

#[cfg(target_os = "linux")]
#[test]
fn invalid_utf8_names_survive_json_apply_journal_and_undo() {
    let w = World::new();
    let file = bytes_path(&w.root, b"caf\xe9 \xff.txt");
    fs::write(&file, b"latin1").unwrap();
    let dir = bytes_path(&w.sorted, b"d\xfe\x80");
    let target = dir.join(file.file_name().unwrap());
    let plan = roundtrip(&plan_of(
        &w,
        vec![
            Action::CreateDir {
                path: w.sorted.clone(),
            },
            Action::CreateDir { path: dir },
            mv(&file, &target),
        ],
    ));
    let json = plan.to_json().unwrap();
    assert!(json.contains("unix_bytes"), "{json}");
    let before = snapshot(&w.root);
    let mut s = w.session(&RealFs);
    let report = run(&w, &mut s, &plan).unwrap();
    assert_eq!(report.status, OperationStatus::Completed, "{report:?}");
    assert_eq!(fs::read(&target).unwrap(), b"latin1");
    let rows = s.journal().actions(report.operation).unwrap();
    assert_eq!(rows[2].action, plan.actions[2]);
    let undo = roundtrip(&build_undo_plan(s.journal(), None).unwrap());
    assert_eq!(
        run(&w, &mut s, &undo).unwrap().status,
        OperationStatus::Completed
    );
    assert_eq!(snapshot(&w.root), before);
}

#[cfg(unix)]
#[test]
fn dotdot_hidden_in_a_non_utf8_path_is_rejected() {
    use std::ffi::OsString;
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    let w = World::new();
    let mut bytes = w.sorted.as_os_str().as_bytes().to_vec();
    bytes.extend_from_slice(b"/\xff/../../../escaped");
    let to = PathBuf::from(OsString::from_vec(bytes));
    let plan = roundtrip(&plan_of(&w, vec![mv(&w.root.join("a.txt"), &to)]));
    let mut s = w.session(&RealFs);
    let err = run(&w, &mut s, &plan).unwrap_err();
    assert!(
        matches!(err, ApplyError::Invalid(ref v) if v.reason() == "not_normalized"),
        "{err:?}"
    );
    assert!(exists(&w.root.join("a.txt")));
}

#[test]
fn nul_byte_in_a_target_name_never_moves_anything_odd() {
    let w = World::new();
    let json = plan_of(
        &w,
        vec![
            Action::CreateDir {
                path: w.sorted.clone(),
            },
            mv(&w.root.join("a.txt"), &w.sorted.join("a.txt")),
        ],
    )
    .to_json()
    .unwrap()
    .replace("sorted/a.txt\"", "sorted/a\\u0000b.txt\"")
    .replace("sorted\\\\a.txt\"", "sorted\\\\a\\u0000b.txt\"");
    let plan = Plan::from_json(&json).unwrap();
    let mut s = w.session(&RealFs);
    match run(&w, &mut s, &plan) {
        Err(ApplyError::Invalid(_)) => {}
        Ok(report) => assert!(
            matches!(
                report.outcomes.last(),
                Some(ActionOutcome::Failed { .. } | ActionOutcome::Skipped { .. })
            ),
            "{report:?}"
        ),
        Err(e) => panic!("unexpected {e:?}"),
    }
    assert_eq!(fs::read(w.root.join("a.txt")).unwrap(), b"alpha");
    if w.sorted.exists() {
        let names: Vec<_> = fs::read_dir(&w.sorted)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert!(names.is_empty(), "something landed in dest: {names:?}");
    }
}

/// Glob / URI / shell metacharacters must be plain bytes everywhere.
#[test]
fn pattern_like_names_are_just_names() {
    let w = World::new();
    let mut names = vec![
        "[ab]{c,d}%20#frag.txt",
        "50% off #1.txt",
        "a{1..3}.txt",
        "~x$HOME.txt",
    ];
    if cfg!(unix) {
        names.extend(["*.txt", "?", "back\\slash", "new\nline", "..\\..\\x", "\\"]);
    }
    let mut actions = vec![Action::CreateDir {
        path: w.sorted.clone(),
    }];
    let sub = w.sorted.join("[x]*?");
    if cfg!(unix) {
        actions.push(Action::CreateDir { path: sub.clone() });
    }
    for (i, name) in names.iter().enumerate() {
        let from = w.root.join(name);
        fs::write(&from, format!("content {i}")).unwrap();
        let dir = if cfg!(unix) && i % 2 == 0 {
            &sub
        } else {
            &w.sorted
        };
        actions.push(mv(&from, &dir.join(name)));
    }
    let plan = roundtrip(&plan_of(&w, actions));
    let report = apply_undo_identity(&w, &plan);
    assert_eq!(report.status, OperationStatus::Completed, "{report:?}");
}

#[test]
fn trailing_separators_never_cause_loss_or_duplicates_in_the_journal() {
    let w = World::new();
    let sep = std::path::MAIN_SEPARATOR;
    let with_sep = |p: &Path| PathBuf::from(format!("{}{sep}", p.display()));
    // Same target spelled with and without a trailing separator.
    let plan = plan_of(
        &w,
        vec![
            Action::CreateDir {
                path: with_sep(&w.sorted),
            },
            mv(&w.root.join("a.txt"), &w.sorted.join("x")),
            mv(&w.root.join("b.jpg"), &with_sep(&w.sorted.join("x"))),
        ],
    );
    let mut s = w.session(&RealFs);
    let err = run(&w, &mut s, &plan).unwrap_err();
    assert!(
        matches!(err, ApplyError::Invalid(ref v) if v.reason() == "duplicate_target"),
        "{err:?}"
    );
    // On Unix, a source with a trailing separator is not a regular file to move
    // (Windows strips the separator and means the same file).
    if cfg!(unix) {
        let plan = plan_of(
            &w,
            vec![Action::Move {
                from: with_sep(&w.root.join("a.txt")),
                to: w.sorted.join("a.txt"),
                stamp: RealFs.entry(&w.root.join("a.txt")).unwrap().1,
                pinned: false,
            }],
        );
        assert!(run(&w, &mut s, &plan).is_err());
    }
    assert!(exists(&w.root.join("a.txt")) && exists(&w.root.join("b.jpg")));
    // A created dir spelled with a trailing separator is undone normally.
    let plan = plan_of(
        &w,
        vec![
            Action::CreateDir {
                path: with_sep(&w.sorted),
            },
            mv(&w.root.join("a.txt"), &w.sorted.join("a.txt")),
        ],
    );
    drop(s);
    apply_undo_identity(&w, &plan);
    assert!(!exists(&w.sorted));
}

#[cfg(unix)]
#[test]
fn windows_separators_on_unix_cannot_climb_out_of_dest() {
    let w = World::new();
    // On Unix `\` is an ordinary byte: this is a sibling of `sorted` named
    // `sorted\..\..\escape`, i.e. outside the destination.
    let sneaky = PathBuf::from(format!("{}\\..\\..\\escape", w.sorted.display()));
    let plan = plan_of(&w, vec![mv(&w.root.join("a.txt"), &sneaky)]);
    let mut s = w.session(&RealFs);
    let err = run(&w, &mut s, &plan).unwrap_err();
    assert!(
        matches!(err, ApplyError::Invalid(ref v) if v.reason() == "outside_dest"),
        "{err:?}"
    );
    // Inside dest, a name containing `..\` is just a name.
    let plan = plan_of(
        &w,
        vec![
            Action::CreateDir {
                path: w.sorted.clone(),
            },
            mv(&w.root.join("a.txt"), &w.sorted.join("..\\..\\x")),
        ],
    );
    drop(s);
    let report = apply_undo_identity(&w, &plan);
    assert_eq!(report.status, OperationStatus::Completed);
}

// ------------------------------------------------------------ permissions

#[cfg(unix)]
#[test]
fn read_only_source_dir_move_fails_and_file_stays() {
    use std::os::unix::fs::PermissionsExt;
    let w = World::new();
    if running_as_root(&w.base) {
        return;
    }
    let ro = w.root.join("ro");
    fs::create_dir(&ro).unwrap();
    let file = ro.join("f.txt");
    fs::write(&file, b"keep me").unwrap();
    let plan = plan_of(
        &w,
        vec![
            Action::CreateDir {
                path: w.sorted.clone(),
            },
            mv(&file, &w.sorted.join("f.txt")),
            mv(&w.root.join("a.txt"), &w.sorted.join("a.txt")),
        ],
    );
    fs::set_permissions(&ro, fs::Permissions::from_mode(0o555)).unwrap();
    let mut s = w.session(&RealFs);
    let report = run(&w, &mut s, &plan);
    fs::set_permissions(&ro, fs::Permissions::from_mode(0o755)).unwrap();
    let report = report.unwrap();
    assert!(
        matches!(report.outcomes[1], ActionOutcome::Failed { .. }),
        "{report:?}"
    );
    assert!(matches!(report.outcomes[2], ActionOutcome::Done { .. }));
    assert_eq!(report.status, OperationStatus::Partial);
    assert_eq!(fs::read(&file).unwrap(), b"keep me");
    assert!(!exists(&w.sorted.join("f.txt")));
}

#[cfg(unix)]
#[test]
fn read_only_source_dir_across_devices_keeps_the_source() {
    use dirust_core::fsops::faulty::{Fault, FaultyFs};
    use std::os::unix::fs::PermissionsExt;
    let w = World::new();
    if running_as_root(&w.base) {
        return;
    }
    let ro = w.root.join("ro");
    fs::create_dir(&ro).unwrap();
    let file = ro.join("f.txt");
    fs::write(&file, b"keep me").unwrap();
    let plan = plan_of(
        &w,
        vec![
            Action::CreateDir {
                path: w.sorted.clone(),
            },
            mv(&file, &w.sorted.join("f.txt")),
        ],
    );
    fs::set_permissions(&ro, fs::Permissions::from_mode(0o555)).unwrap();
    let faulty = FaultyFs::new(RealFs);
    faulty.inject(Fault::RenameCrossesDevices { from: file.clone() });
    let mut s = w.session(&faulty);
    let report = w.run_with(&faulty, &mut s, &plan, &NoProgress, &CancelToken::default());
    fs::set_permissions(&ro, fs::Permissions::from_mode(0o755)).unwrap();
    let report = report.unwrap();
    assert!(
        matches!(report.outcomes[1], ActionOutcome::Failed { .. }),
        "{report:?}"
    );
    assert_eq!(fs::read(&file).unwrap(), b"keep me");
}

// ------------------------------------------------------------ vanishing / swapped destinations

#[test]
fn destination_dir_removed_between_plan_and_apply() {
    let w = World::new();
    fs::create_dir(&w.sorted).unwrap();
    let plan = plan_of(
        &w,
        vec![
            mv(&w.root.join("a.txt"), &w.sorted.join("a.txt")),
            mv(&w.root.join("b.jpg"), &w.sorted.join("b.jpg")),
        ],
    );
    fs::remove_dir(&w.sorted).unwrap();
    let mut s = w.session(&RealFs);
    let report = run(&w, &mut s, &plan).unwrap();
    assert!(
        report
            .outcomes
            .iter()
            .all(|o| matches!(o, ActionOutcome::Failed { .. })),
        "{report:?}"
    );
    assert_eq!(report.status, OperationStatus::Partial);
    assert_eq!(fs::read(w.root.join("a.txt")).unwrap(), b"alpha");
    assert_eq!(fs::read(w.root.join("b.jpg")).unwrap(), b"bravo!");
}

#[test]
fn parent_of_planned_dir_removed_stops_the_plan() {
    let w = World::new();
    fs::create_dir(&w.sorted).unwrap();
    let sub = w.sorted.join("sub");
    let plan = plan_of(
        &w,
        vec![
            Action::CreateDir { path: sub.clone() },
            mv(&w.root.join("a.txt"), &sub.join("a.txt")),
        ],
    );
    fs::remove_dir(&w.sorted).unwrap();
    let mut s = w.session(&RealFs);
    let report = run(&w, &mut s, &plan).unwrap();
    assert_eq!(report.status, OperationStatus::Stopped, "{report:?}");
    assert_eq!(report.outcomes.len(), 1);
    assert!(exists(&w.root.join("a.txt")));
}

#[cfg(unix)]
#[test]
fn destination_swapped_for_a_symlink_after_planning_is_rejected() {
    let w = World::new();
    let outside = w.base.join("outside");
    fs::create_dir(&outside).unwrap();
    let sub = w.sorted.join("sub");
    fs::create_dir_all(&sub).unwrap();
    let plan = plan_of(&w, vec![mv(&w.root.join("a.txt"), &sub.join("a.txt"))]);
    fs::remove_dir(&sub).unwrap();
    std::os::unix::fs::symlink(&outside, &sub).unwrap();
    let mut s = w.session(&RealFs);
    let err = run(&w, &mut s, &plan).unwrap_err();
    assert!(matches!(err, ApplyError::Invalid(_)), "{err:?}");
    assert!(exists(&w.root.join("a.txt")));
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
}

// ------------------------------------------------------------ symlinks

#[cfg(unix)]
#[test]
fn symlink_loops_inside_a_plan_are_harmless() {
    use std::os::unix::fs::symlink;
    let w = World::new();
    fs::create_dir(&w.sorted).unwrap();
    let dloop = w.sorted.join("loop");
    symlink(&dloop, &dloop).unwrap();
    let rloop = w.root.join("rloop");
    symlink(&rloop, &rloop).unwrap();
    let a = w.root.join("a.txt");
    let mut s = w.session(&RealFs);

    // Through the loop: cannot be resolved -> rejected.
    let plan = plan_of(&w, vec![mv(&a, &dloop.join("a.txt"))]);
    assert!(matches!(
        run(&w, &mut s, &plan),
        Err(ApplyError::Invalid(_))
    ));

    // Onto the loop itself: an existing entry, never replaced.
    let plan = plan_of(&w, vec![mv(&a, &dloop)]);
    let report = run(&w, &mut s, &plan).unwrap();
    assert_eq!(
        report.outcomes,
        vec![ActionOutcome::Skipped {
            seq: 0,
            reason: SkipReason::DestinationExists
        }]
    );
    assert!(
        fs::symlink_metadata(&dloop)
            .unwrap()
            .file_type()
            .is_symlink()
    );

    // Moving the loop itself: not a regular file.
    let plan = plan_of(
        &w,
        vec![Action::Move {
            from: rloop.clone(),
            to: w.sorted.join("rloop"),
            stamp: RealFs.entry(&rloop).unwrap().1,
            pinned: false,
        }],
    );
    assert!(matches!(
        run(&w, &mut s, &plan),
        Err(ApplyError::StalePlan { .. })
    ));

    // Removing it as an "empty dir": never.
    let plan = plan_of(
        &w,
        vec![Action::RemoveEmptyDir {
            path: rloop.clone(),
        }],
    );
    let _ = run(&w, &mut s, &plan);
    assert!(
        fs::symlink_metadata(&rloop).is_ok(),
        "symlink loop was removed"
    );

    // Root itself is a loop: unresolvable.
    let mut plan = plan_of(&w, vec![]);
    plan.roots = vec![rloop.join("x")];
    assert!(matches!(
        run(&w, &mut s, &plan),
        Err(ApplyError::Invalid(_))
    ));
    assert_eq!(fs::read(&a).unwrap(), b"alpha");
}

#[cfg(unix)]
#[test]
fn symlinks_pointing_outside_the_root_are_never_followed() {
    use std::os::unix::fs::symlink;
    let w = World::new();
    let outside = w.base.join("outside");
    fs::create_dir_all(outside.join("empty")).unwrap();
    fs::write(outside.join("secret.txt"), b"not yours").unwrap();
    symlink(outside.join("secret.txt"), w.root.join("lnfile")).unwrap();
    symlink(&outside, w.root.join("lndir")).unwrap();
    symlink(outside.join("empty"), w.root.join("lnempty")).unwrap();
    fs::create_dir(&w.sorted).unwrap();
    let mut s = w.session(&RealFs);

    // A symlink source, with the stamp of its target: still not a regular file.
    let plan = plan_of(
        &w,
        vec![Action::Move {
            from: w.root.join("lnfile"),
            to: w.sorted.join("lnfile"),
            stamp: RealFs.entry(&outside.join("secret.txt")).unwrap().1,
            pinned: false,
        }],
    );
    assert!(matches!(
        run(&w, &mut s, &plan),
        Err(ApplyError::StalePlan { .. })
    ));

    // A file reached through a symlinked dir: outside the root.
    let plan = plan_of(
        &w,
        vec![mv(
            &w.root.join("lndir/secret.txt"),
            &w.sorted.join("s.txt"),
        )],
    );
    let err = run(&w, &mut s, &plan).unwrap_err();
    assert!(
        matches!(err, ApplyError::Invalid(ref v) if v.reason() == "outside_root"),
        "{err:?}"
    );

    // RemoveEmptyDir on a link to an empty dir outside: neither is removed.
    let plan = plan_of(
        &w,
        vec![Action::RemoveEmptyDir {
            path: w.root.join("lnempty"),
        }],
    );
    let _ = run(&w, &mut s, &plan);
    assert!(
        outside.join("empty").is_dir(),
        "outside dir removed through a link"
    );
    assert!(fs::symlink_metadata(w.root.join("lnempty")).is_ok());

    // RemoveEmptyDir through a symlinked parent: outside the root.
    let plan = plan_of(
        &w,
        vec![Action::RemoveEmptyDir {
            path: w.root.join("lndir/empty"),
        }],
    );
    assert!(matches!(
        run(&w, &mut s, &plan),
        Err(ApplyError::Invalid(_))
    ));
    assert!(outside.join("empty").is_dir());
    assert_eq!(fs::read(outside.join("secret.txt")).unwrap(), b"not yours");
}

#[cfg(unix)]
#[test]
fn move_into_the_data_dir_through_a_symlink_is_rejected() {
    let w = World::new();
    drop(w.session(&RealFs)); // creates data/
    fs::create_dir(&w.sorted).unwrap();
    std::os::unix::fs::symlink(w.base.join("data"), w.sorted.join("d")).unwrap();
    let plan = plan_of(
        &w,
        vec![mv(
            &w.root.join("a.txt"),
            &w.sorted.join("d").join("journal.db-wal2"),
        )],
    );
    let mut s = w.session(&RealFs);
    assert!(matches!(
        run(&w, &mut s, &plan),
        Err(ApplyError::Invalid(_))
    ));
    assert!(exists(&w.root.join("a.txt")));
}

#[cfg(unix)]
#[test]
fn move_onto_a_hard_link_of_itself_is_skipped_and_both_names_stay() {
    let w = World::new();
    fs::create_dir(&w.sorted).unwrap();
    let a = w.root.join("a.txt");
    let link = w.sorted.join("a.txt");
    fs::hard_link(&a, &link).unwrap();
    let mut s = w.session(&RealFs);
    let report = run(&w, &mut s, &plan_of(&w, vec![mv(&a, &link)])).unwrap();
    assert_eq!(
        report.outcomes,
        vec![ActionOutcome::Skipped {
            seq: 0,
            reason: SkipReason::DestinationExists
        }]
    );
    assert!(exists(&a) && exists(&link));
}

// ------------------------------------------------------------ case-insensitive volumes

fn case_insensitive(dir: &Path) -> bool {
    let probe = dir.join("CaseProbe");
    fs::write(&probe, b"").unwrap();
    let insensitive = dir.join("caseprobe").exists();
    fs::remove_file(&probe).unwrap();
    insensitive
}

#[test]
fn case_only_collisions_never_replace() {
    let w = World::new();
    if !case_insensitive(&w.base) {
        return;
    }
    fs::create_dir(&w.sorted).unwrap();
    fs::write(w.sorted.join("report.pdf"), b"existing").unwrap();
    let mut s = w.session(&RealFs);
    let report = run(
        &w,
        &mut s,
        &plan_of(
            &w,
            vec![mv(&w.root.join("a.txt"), &w.sorted.join("Report.pdf"))],
        ),
    )
    .unwrap();
    assert_eq!(
        report.outcomes,
        vec![ActionOutcome::Skipped {
            seq: 0,
            reason: SkipReason::DestinationExists
        }]
    );
    assert_eq!(fs::read(w.sorted.join("report.pdf")).unwrap(), b"existing");
    assert_eq!(fs::read(w.root.join("a.txt")).unwrap(), b"alpha");

    // Two targets differing only by case.
    let plan = plan_of(
        &w,
        vec![
            mv(&w.root.join("a.txt"), &w.sorted.join("X.txt")),
            mv(&w.root.join("b.jpg"), &w.sorted.join("x.txt")),
        ],
    );
    match run(&w, &mut s, &plan) {
        Err(ApplyError::Invalid(v)) => assert_eq!(v.reason(), "duplicate_target"),
        Ok(r) => assert!(
            matches!(
                r.outcomes[1],
                ActionOutcome::Skipped {
                    reason: SkipReason::DestinationExists,
                    ..
                }
            ),
            "{r:?}"
        ),
        Err(e) => panic!("{e:?}"),
    }
    assert!(exists(&w.root.join("b.jpg")));
}

#[test]
fn case_variant_of_existing_dir_is_unchanged_and_never_removed_by_undo() {
    let w = World::new();
    if !case_insensitive(&w.base) {
        return;
    }
    fs::create_dir_all(w.sorted.join("docs")).unwrap();
    let plan = plan_of(
        &w,
        vec![
            Action::CreateDir {
                path: w.sorted.join("Docs"),
            },
            mv(&w.root.join("a.txt"), &w.sorted.join("Docs").join("a.txt")),
        ],
    );
    let mut s = w.session(&RealFs);
    let report = run(&w, &mut s, &plan).unwrap();
    assert!(matches!(
        report.outcomes[0],
        ActionOutcome::Unchanged { .. }
    ));
    let undo = build_undo_plan(s.journal(), None).unwrap();
    run(&w, &mut s, &undo).unwrap();
    assert!(
        w.sorted.join("docs").is_dir(),
        "pre-existing dir removed by undo"
    );
}

// ------------------------------------------------------------ long paths (Windows)

#[cfg(windows)]
#[test]
fn very_long_paths_apply_and_undo() {
    let w = World::new();
    let mut deep = w.root.clone();
    while deep.as_os_str().len() < 300 {
        deep.push("a_fairly_long_directory_name_0123456789");
    }
    fs::create_dir_all(&deep).unwrap();
    let file = deep.join("f.txt");
    fs::write(&file, b"deep").unwrap();
    let mut target_dir = w.sorted.clone();
    let mut actions = vec![Action::CreateDir {
        path: target_dir.clone(),
    }];
    while target_dir.as_os_str().len() < 300 {
        target_dir.push("another_long_directory_name_abcdefghij");
        actions.push(Action::CreateDir {
            path: target_dir.clone(),
        });
    }
    let target = target_dir.join("f.txt");
    actions.push(mv(&file, &target));
    let report = apply_undo_identity(&w, &plan_of(&w, actions));
    assert_eq!(report.status, OperationStatus::Completed, "{report:?}");
}

// ------------------------------------------------------------ real cross-device move

#[cfg(target_os = "linux")]
#[test]
fn real_cross_device_move_and_undo() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let w = World::new();
    let other = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let dest = RealFs.canonicalize(other.path()).unwrap().join("dest");
    if fs::metadata(&w.base).unwrap().dev() == fs::metadata(other.path()).unwrap().dev() {
        return; // temp dir and target dir share a filesystem here
    }
    let a = w.root.join("a.txt");
    fs::set_permissions(&a, fs::Permissions::from_mode(0o640)).unwrap();
    let before_meta = fs::metadata(&a).unwrap();
    let before = snapshot(&w.root);
    let plan = Plan {
        dest: Some(dest.clone()),
        ..plan_of(
            &w,
            vec![
                Action::CreateDir { path: dest.clone() },
                mv(&a, &dest.join("a.txt")),
            ],
        )
    };
    let mut s = w.session(&RealFs);
    let report = run(&w, &mut s, &plan).unwrap();
    assert_eq!(report.status, OperationStatus::Completed, "{report:?}");
    let after_meta = fs::metadata(dest.join("a.txt")).unwrap();
    assert_eq!(fs::read(dest.join("a.txt")).unwrap(), b"alpha");
    assert_eq!(after_meta.mtime(), before_meta.mtime());
    assert_eq!(after_meta.mtime_nsec(), before_meta.mtime_nsec());
    assert_eq!(after_meta.mode() & 0o7777, 0o640);
    assert!(!exists(&a));
    assert_eq!(fs::read_dir(&dest).unwrap().count(), 1, "temp file left");
    // Undoing it is covered by
    // undo_of_a_temp_rooted_operation_into_a_non_temp_dest_is_possible.
    drop(before);
}

/// The temp-path rule allows organizing *from* a root inside the OS temp dir
/// into a destination outside it. The undo of such an operation moves files
/// back into the temp dir: it must be allowed, or the operation can never be
/// reverted (spec §2 goal 5, §5.8).
#[test]
fn undo_of_a_temp_rooted_operation_into_a_non_temp_dest_is_possible() {
    let w = World::new(); // root inside the OS temp dir
    let other = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let dest = RealFs.canonicalize(other.path()).unwrap().join("dest");
    let before = snapshot(&w.root);
    let plan = Plan {
        dest: Some(dest.clone()),
        ..plan_of(
            &w,
            vec![
                Action::CreateDir { path: dest.clone() },
                mv(&w.root.join("a.txt"), &dest.join("a.txt")),
            ],
        )
    };
    let mut s = w.session(&RealFs);
    let report = run(&w, &mut s, &plan).unwrap();
    assert_eq!(report.status, OperationStatus::Completed, "{report:?}");
    let undo = build_undo_plan(s.journal(), None).unwrap();
    let undone = run(&w, &mut s, &undo);
    assert!(
        matches!(&undone, Ok(r) if r.status == OperationStatus::Completed),
        "the journaled operation cannot be undone: {undone:?}\nundo plan: {undo:#?}"
    );
    assert_eq!(snapshot(&w.root), before);
    assert!(!exists(&dest));
}

#[cfg(target_os = "linux")]
#[test]
fn real_cross_device_disk_error_on_copy_keeps_source() {
    use dirust_core::fsops::faulty::{Fault, FaultyFs, FsOp};
    use std::os::unix::fs::MetadataExt;
    let w = World::new();
    let other = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let dest = RealFs.canonicalize(other.path()).unwrap().join("dest");
    if fs::metadata(&w.base).unwrap().dev() == fs::metadata(other.path()).unwrap().dev() {
        return;
    }
    fs::create_dir(&dest).unwrap();
    let a = w.root.join("a.txt");
    let tmp = dest.join(dirust_core::plan::temp_name_for(1, 0));
    let faulty = FaultyFs::new(RealFs);
    faulty.inject(Fault::FailOp {
        op: FsOp::Hash,
        path: tmp,
        kind: std::io::ErrorKind::StorageFull,
    });
    let plan = Plan {
        dest: Some(dest.clone()),
        ..plan_of(&w, vec![mv(&a, &dest.join("a.txt"))])
    };
    let mut s = w.session(&faulty);
    let report = w
        .run_with(&faulty, &mut s, &plan, &NoProgress, &CancelToken::default())
        .unwrap();
    assert!(
        matches!(report.outcomes[0], ActionOutcome::Failed { .. }),
        "{report:?}"
    );
    assert_eq!(fs::read(&a).unwrap(), b"alpha");
    assert_eq!(
        fs::read_dir(&dest).unwrap().count(),
        0,
        "temp copy left behind"
    );
}
