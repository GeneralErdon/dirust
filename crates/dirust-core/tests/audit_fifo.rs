#![allow(clippy::unwrap_used, clippy::expect_used)]
#![cfg(unix)]
//! Auditor: special files. Kept in its own test binary because it spawns
//! `mkfifo`, and a child forked from a test thread briefly inherits the
//! apply-lock fd of sessions open in other threads (spurious `Locked`).

use std::fs;

mod common;

use common::World;
use dirust_core::fsops::RealFs;
use dirust_core::progress::{CancelToken, NoProgress};
use dirust_core::undo::build_undo_plan;

#[cfg(unix)]
#[test]
fn undo_never_reads_a_fifo_left_in_place_of_a_moved_file() {
    use std::sync::mpsc;
    use std::time::Duration;
    let w = World::new();
    let mut s = w.session(&RealFs);
    w.run(&mut s, &w.plan()).unwrap();
    let moved = w.sorted.join("a.txt");
    fs::remove_file(&moved).unwrap();
    let status = std::process::Command::new("mkfifo").arg(&moved).status();
    if !matches!(status, Ok(s) if s.success()) {
        return; // no mkfifo on this system
    }
    let undo = build_undo_plan(s.journal(), None).unwrap();
    let (tx, rx) = mpsc::channel();
    let base = w.base.clone();
    let handle = std::thread::spawn(move || {
        let r = w
            .run_with(&RealFs, &mut s, &undo, &NoProgress, &CancelToken::default())
            .map(|r| r.outcomes);
        tx.send(format!("{r:?}")).unwrap();
        (w, s)
    });
    let outcome = rx
        .recv_timeout(Duration::from_secs(20))
        .unwrap_or_else(|_| panic!("undo hung on a FIFO under {}", base.display()));
    assert!(outcome.contains("NotARegularFile"), "{outcome}");
    let _ = handle.join();
}
