# M1 — Core Engine Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Build the safety core of `dirust`: plans, validation, a journaled executor that never overwrites or loses files, crash reconciliation and undo, plus a minimal CLI (`apply`, `history`, `undo`) that is equally usable by humans and AI agents.

**Architecture:** Cargo workspace with `dirust-core` (library, never prints or prompts) and `dirust-cli` (binary `dirust`). Every disk change goes compute `Plan` → validate → approve → `apply`, with each action journaled to SQLite as `pending` before touching disk. Filesystem access goes through a small `FileSystem` trait so tests can inject faults.

**Tech Stack:** Rust 1.99 (edition 2024), `serde`/`serde_json`, `rusqlite` (bundled), `blake3`, `thiserror`, `directories`, `rustix` (Linux), `libc` 0.2 (macOS), `windows-sys` (Windows), `clap` 4 (derive), `anyhow` and `ctrlc` (CLI only). Tests: `tempfile`, `proptest`, `assert_cmd`, `assert_fs`, `predicates`.

**Spec:** `docs/superpowers/specs/2026-12-14-dirust-design.md` · **Roadmap:** `docs/superpowers/plans/2026-12-14-dirust-roadmap.md`

## Global Constraints

- Branch `feature/core-engine` off `develop`; PR back to `develop` at the end. GitHub ops as `GeneralErdon` (`GH_TOKEN=$(gh auth token -u GeneralErdon) gh …`).
- `edition = "2024"`, `rust-version = "1.99"`, stable toolchain with `clippy` and `rustfmt`.
- Everything in English: identifiers, comments, docs, commit messages, JSON keys (`snake_case`), error codes.
- `dirust-core` never prints, prompts, reads stdin or exits: enforced by `#![deny(clippy::print_stdout, clippy::print_stderr)]` in `lib.rs`.
- No `unwrap()`/`expect()` outside tests (`clippy::unwrap_used = "deny"`, `expect_used = "deny"`; `clippy.toml`: `allow-unwrap-in-tests = true`, `allow-expect-in-tests = true`).
- Borrow over clone: take `&Path`/`&str`, own `PathBuf` only where stored. `clippy::redundant_clone`, `implicit_clone`, `needless_pass_by_value` at `warn` (CI runs `-D warnings`).
- `unsafe_code = "deny"` workspace-wide; the only allowed exception is `fsops/noreplace.rs`, with a `// SAFETY:` comment per block.
- No regex anywhere in M1.
- Never overwrite: every rename uses the no-replace primitive (spec §5.5).
- Exit codes: `0` success · `1` error · `2` usage error · `3` confirmation required · `4` partial success/conflicts.
- `--json`: exactly one JSON document on stdout for every outcome, including errors; logs to stderr.
- Test isolation: env vars `DIRUST_DATA_DIR` and `DIRUST_CONFIG_DIR` override the standard dirs *(design call)*.
- Every integration test file starts with `#![allow(clippy::unwrap_used, clippy::expect_used)]` (the clippy.toml test allowances don't cover helper fns). Non-test code never unwraps a `Mutex`: use `lock().unwrap_or_else(PoisonError::into_inner)`.
- Action sequence numbers are `u32` everywhere (`seq: u32`).
- Every `thiserror` variant carries an `#[error("…")]` message (English, lowercase, no trailing period); the plan lists variants only.
- Every apply goes through a core `Session` (lock → journal → reconcile). Neither the CLI nor Tauri may open the journal for writing any other way.
- Temp-path rule *(design call, closes the "move my files to /tmp" attack without breaking tests)*: a plan may target a path inside the OS temp dir only if its root(s) are inside that temp dir too.

## Review Focus

1. **Hand-edited plan with the same source twice, or a move onto itself** (`from == to`): must be rejected by validation, not half-applied. → Task 7, `rejects_duplicate_sources_and_self_moves`.
2. **First run on a clean machine:** the data dir doesn't exist yet; `history` and `apply` must create it, not error. → Task 6, `open_creates_missing_parent_dirs`.
3. **Ctrl+C in the middle of an apply:** finishes the current action, journal stays consistent, `undo` reverts what was done. → Task 8, `cancel_mid_apply_then_undo_restores_tree`.
4. **Case-insensitive filesystems** (macOS/Windows default): moving onto `Report.pdf` when `report.pdf` exists must be a conflict, never a replace. → Task 4, `noreplace_is_case_insensitive_aware` (runs only when the temp dir is case-insensitive).
5. **Symlinked folder inside the destination** (`dest/link -> /etc`): validation must resolve real paths, not trust text. → Task 7, `symlinked_intermediate_dir_is_rejected`.
6. **Garbage or huge plan files** (truncated JSON, wrong types, 10 MB of junk): clean `invalid_plan` error, no panic. → Task 2, `from_json_rejects_garbage_without_panicking` (proptest over arbitrary strings).

---

## File Structure

```
Cargo.toml                       # workspace, shared deps, lints
rust-toolchain.toml              # channel = "stable", components clippy, rustfmt
clippy.toml
deny.toml
README.md                        # short: what it is, status, build
.github/workflows/ci.yml
.github/dependabot.yml
crates/dirust-core/
  Cargo.toml                     # feature "test-util" exposes FaultyFs + journal fault hooks
  src/lib.rs
  src/pathcodec.rs               # lossless OS path <-> JSON / bytes
  src/plan.rs                    # Plan, Action, OperationKind, FileStamp, PlanSummary
  src/paths.rs                   # AppDirs, ProtectedPaths, path normalization checks
  src/progress.rs                # ProgressSink, Event, CancelToken
  src/fsops/mod.rs               # FileSystem trait, EntryKind
  src/fsops/real.rs              # RealFs
  src/fsops/noreplace.rs         # per-OS no-replace rename
  src/fsops/mover.rs             # move_file: rename or verified cross-device copy
  src/fsops/faulty.rs            # FaultyFs (cfg test / feature test-util)
  src/journal/mod.rs             # Journal, records, statuses
  src/journal/schema.rs          # migrations
  src/journal/lock.rs            # ApplyLock
  src/journal/reconcile.rs       # crash recovery of pending rows
  src/session.rs                 # Session: apply lock + journal + reconcile
  src/execute/mod.rs             # apply(), ApplyReport, failure policy
  src/execute/validate.rs        # plan re-validation by operation kind
  src/undo.rs                    # build_undo_plan
  tests/                         # integration tests per task (named below)
crates/dirust-cli/
  Cargo.toml
  src/main.rs                    # parse, dispatch, map to exit code
  src/cli.rs                     # clap definitions
  src/output.rs                  # Human / Json rendering, error codes
  src/exit.rs                    # ExitStatus enum
  src/confirm.rs                 # y/N approval for non-destructive plans
  src/commands/{mod,apply,history,undo}.rs
  tests/
```

---

### Task 1: Workspace, lints, CI

**Files:**
- Create: `Cargo.toml`, `rust-toolchain.toml`, `clippy.toml`, `deny.toml`, `README.md`, `.github/workflows/ci.yml`, `.github/dependabot.yml`, `crates/dirust-core/{Cargo.toml,src/lib.rs}`, `crates/dirust-cli/{Cargo.toml,src/main.rs}`
- Test: `crates/dirust-cli/tests/cli_version.rs`

**Interfaces:**
- Produces: workspace with members `crates/dirust-core`, `crates/dirust-cli`; package versions `0.1.0`; binary name `dirust`; `[workspace.dependencies]` pinning every crate in Tech Stack at its latest version (check with `cargo search` at implementation time; `libc` on `0.2`, not the 1.0 alpha); `license = "MIT"`, `repository = "https://github.com/GeneralErdon/dirust"`.

- [ ] **Step 1: Create the feature branch**

Run: `git checkout develop && git pull && git checkout -b feature/core-engine`

- [ ] **Step 2: Write the failing test** `crates/dirust-cli/tests/cli_version.rs`

```rust
#[test]
fn prints_version() {
    assert_cmd::Command::cargo_bin("dirust").unwrap()
        .arg("--version").assert().success()
        .stdout(predicates::str::starts_with("dirust 0.1.0"));
}
```

- [ ] **Step 3: Run it to verify it fails** — `cargo test -p dirust-cli --test cli_version`. Expected: compile error / FAIL (no workspace yet).

- [ ] **Step 4: Create the workspace files**

`Cargo.toml` `[workspace.lints]`: `rust.unsafe_code = "deny"`; clippy `unwrap_used`, `expect_used` = `deny`; `redundant_clone`, `implicit_clone`, `needless_pass_by_value`, `clone_on_ref_ptr`, `dbg_macro`, `todo` = `warn`. Both crates set `[lints] workspace = true`. `lib.rs` carries the `print_stdout`/`print_stderr` deny. `main.rs`: minimal clap `Parser` with `#[command(name = "dirust", version)]`.

`ci.yml`: on push and pull_request to `master`/`develop`/`feature/**`. Job `check` (ubuntu): `cargo fmt --check`, `cargo clippy --workspace --all-targets --all-features -- -D warnings`. Job `test`: matrix `ubuntu-latest`, `windows-latest`, `macos-latest`, `cargo test --workspace --all-features`. Job `deny`: `EmbarkStudios/cargo-deny-action`. Use `dtolnay/rust-toolchain@stable` and `Swatinem/rust-cache`.

`dependabot.yml`: weekly `cargo` (directory `/`) and `github-actions`.

`deny.toml`: allow licenses MIT, Apache-2.0, Apache-2.0 WITH LLVM-exception, BSD-2/3-Clause, ISC, Unicode-3.0, Zlib, CC0-1.0; advisories deny vulnerabilities.

- [ ] **Step 5: Verify** — `cargo test --workspace` PASS; `cargo clippy --workspace --all-targets --all-features -- -D warnings` clean; `cargo fmt --check` clean.

- [ ] **Step 6: Commit** — `git add -A && git commit -m "chore: scaffold workspace, lints and CI"`

---

### Task 2: Path codec and plan model

**Files:**
- Create: `crates/dirust-core/src/pathcodec.rs`, `crates/dirust-core/src/plan.rs`
- Test: `crates/dirust-core/tests/plan_model.rs`

**Interfaces:**
- Produces:
  - `pathcodec::serde_path` (use via `#[serde(with = "crate::pathcodec::serde_path")]` on `PathBuf` fields) and `serde_opt_path`, `serde_vec_path`. Encoding: valid UTF-8 → JSON string; otherwise `{"unix_bytes": "<lowercase hex>"}` on Unix, `{"windows_wide": "<hex of u16 little-endian>"}` on Windows. Decoding a foreign-OS form → error.
  - `pub const PLAN_FORMAT_VERSION: u32 = 1;`
  - `#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)] pub struct FileStamp { pub size: u64, pub mtime_ns: i64 }` and `FileStamp::from_metadata(&std::fs::Metadata) -> io::Result<FileStamp>` (mtime before 1970 → negative `mtime_ns`; `modified()` errors propagate).
  - `#[non_exhaustive] #[serde(rename_all = "snake_case")] pub enum OperationKind { Organize, Undo }` (later milestones add `Dupes`, `Clean`).
  - `#[non_exhaustive] #[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)] pub enum Action { CreateDir { path }, Move { from, to, stamp: FileStamp }, RemoveEmptyDir { path } }` (paths `PathBuf` with `serde_path`). `Action::is_destructive(&self) -> bool` (all `false` in M1).
  - `#[serde(deny_unknown_fields)] pub struct Plan { pub format_version: u32, pub kind: OperationKind, pub roots: Vec<PathBuf>, pub dest: Option<PathBuf>, pub undo_of: Option<i64>, pub actions: Vec<Action> }`
  - `Plan::to_json(&self) -> Result<String, PlanError>` (pretty), `Plan::from_json(&str) -> Result<Plan, PlanError>`, `Plan::is_destructive(&self) -> bool`, `Plan::summary(&self) -> PlanSummary { create_dirs: usize, moves: usize, remove_dirs: usize, bytes_moved: u64 }`.
  - `pub fn temp_name_for(op: i64, seq: u32) -> OsString` = `format!(".dirust-tmp-{op}-{seq}")`; `pub const TEMP_PREFIX: &str = ".dirust-tmp-"`. Deterministic per action, so reconcile removes exactly one known file.
  - `#[derive(thiserror::Error)] pub enum PlanError { #[error("invalid plan JSON: {0}")] Json(#[from] serde_json::Error), #[error("unsupported plan format version {0}")] UnsupportedVersion(u32) }`.

- [ ] **Step 1: Write the failing tests** `tests/plan_model.rs`:
  - `utf8_path_serializes_as_plain_string`: `Action::CreateDir{path:"/tmp/año 📁".into()}` → JSON contains `"path":"/tmp/año 📁"`.
  - `non_utf8_unix_path_roundtrips` (`#[cfg(unix)]`): path from bytes `b"/tmp/bad\xff"` → JSON contains `"unix_bytes":"2f746d702f626164ff"`; `from_json(to_json(p)) == p`.
  - `plan_roundtrips_through_json`: plan with one of each action → equal after roundtrip.
  - `rejects_unsupported_version`: JSON with `"format_version": 2` → `PlanError::UnsupportedVersion(2)`.
  - `rejects_unknown_action_and_fields`: `"op":"format_disk"` → `PlanError::Json`; extra top-level field `"evil":1` → `PlanError::Json`.
  - `stamp_handles_pre_epoch_mtime`: file with mtime 1960-01-01 → `mtime_ns < 0`, roundtrips.
  - `summary_counts_actions`: 2 moves (sizes 10, 5), 1 create, 1 remove → `PlanSummary{create_dirs:1, moves:2, remove_dirs:1, bytes_moved:15}`; `is_destructive() == false`.
  - `from_json_rejects_garbage_without_panicking`: `proptest!` over `".{0,4096}"` strings and over truncations of a valid plan JSON → always `Err`, never panics.

- [ ] **Step 2: Run** `cargo test -p dirust-core --test plan_model` — Expected: FAIL (modules missing).
- [ ] **Step 3: Implement** `pathcodec.rs` (via `OsStrExt::as_bytes` / `OsStringExt::from_vec` on Unix, `encode_wide`/`OsString::from_wide` on Windows; hand-written hex, no extra crate) and `plan.rs` as specified. `from_json` checks `format_version` before returning.
- [ ] **Step 4: Run** the tests — Expected: PASS.
- [ ] **Step 5: Commit** — `git commit -am "feat(core): plan model with lossless path codec"` (add new files first).

---

### Task 3: App dirs and protected paths

**Files:**
- Create: `crates/dirust-core/src/paths.rs`
- Test: `crates/dirust-core/tests/paths.rs`

**Interfaces:**
- Produces:
  - `pub struct AppDirs { pub config_dir: PathBuf, pub data_dir: PathBuf }`; `AppDirs::discover() -> Result<AppDirs, PathsError>`: `DIRUST_CONFIG_DIR` / `DIRUST_DATA_DIR` if set **and absolute**, otherwise `directories::ProjectDirs::from("", "", "dirust")`. `AppDirs::journal_path(&self) -> PathBuf` = `data_dir/journal.db`; `lock_path` = `data_dir/apply.lock`.
  - `pub struct ProtectedPaths { /* exact: Vec<PathBuf>, subtrees: Vec<PathBuf> */ }`; `ProtectedPaths::new(home: &Path, app: &AppDirs) -> ProtectedPaths`; `is_protected(&self, path: &Path) -> bool`.
    - **Exact** (protected as the path itself, contents allowed): filesystem roots (`/`, every drive root on Windows), `home`, every ancestor of `home`.
    - **Subtrees** (protected with everything inside): Unix `/bin /boot /dev /etc /lib /lib32 /lib64 /proc /run /sbin /sys /usr /var`, macOS also `/System /Library /private /Applications`, Windows `%SystemRoot%`, `%ProgramFiles%`, `%ProgramFiles(x86)%`, `%ProgramData%`; plus `app.config_dir` and `app.data_dir`.
    - **Exemptions** (checked before subtrees; app dirs stay protected): anything within `home` (covers `/var/home/<user>` on Fedora Atomic), `/run/media`, `/var/folders` and `/private/var/folders` (macOS per-user temp), and the OS temp dir (`std::env::temp_dir()`).
    - Comparisons are case-insensitive on macOS and Windows (component-wise, `to_lowercase` per component), case-sensitive elsewhere.
  - `ProtectedPaths::temp_dir(&self) -> &Path` (canonicalized `std::env::temp_dir()`), used by the temp-path rule in Task 7.
  - `pub fn check_normalized_absolute(path: &Path) -> Result<(), PathsError>`: absolute, and no `.`/`..` components. `PathsError::{NotAbsolute(PathBuf), NotNormalized(PathBuf), NoHome}`.
  - `pub fn is_within(child: &Path, parent: &Path) -> bool`: component-wise `starts_with` (never string prefix; `/home/a/Downloads2` is not within `/home/a/Downloads`), same case rule as above. `pub fn is_strictly_within(child, parent) -> bool` = within and not equal.

- [ ] **Step 1: Failing tests** `tests/paths.rs` (build `ProtectedPaths::new` with a fake home `/home/ana` and fake `AppDirs` under `/home/ana/.local/share/dirust`, Unix-gated where paths are Unix):
  - `root_home_and_ancestors_are_protected`: `/`, `/home`, `/home/ana` → true.
  - `files_inside_home_are_not_protected`: `/home/ana/Downloads/a.pdf` → false.
  - `system_subtrees_are_protected`: `/etc/passwd`, `/usr/bin/ls` → true; `/etcetera/x` → false.
  - `home_under_var_is_not_protected`: home `/var/home/ana` → `/var/home/ana/Downloads/x` false, `/var/lib/x` true.
  - `removable_media_and_macos_tempdirs_are_allowed`: `/run/media/ana/USB/x`, `/var/folders/ab/T/x` → false; `/run/user/1000/x` → true.
  - `case_insensitive_platforms_fold_case` (`#[cfg(any(windows, target_os = "macos"))]`): `is_within("/Users/Ana/Docs/x", "/users/ana/docs") == true`.
  - `app_dirs_are_protected`: `/home/ana/.local/share/dirust/journal.db` → true.
  - `is_within_is_component_wise`: `is_within("/a/Downloads2/x", "/a/Downloads") == false`; `is_within("/a/Downloads/x", "/a/Downloads") == true`.
  - `normalization_rejects_relative_and_dotdot`: `"a/b"` → `NotAbsolute`; `"/a/../b"` → `NotNormalized`; `"/a/./b"` → `NotNormalized`.
  - `env_override_must_be_absolute`: with `DIRUST_DATA_DIR=relative/dir` → `discover()` ignores it and falls back (test sets env in a child process via `assert_cmd`-free helper: run the check in a `#[test]` guarded by a process-wide mutex, since `set_var` is `unsafe` in edition 2024 — prefer making `discover_from(env: impl Fn(&str) -> Option<OsString>)` the testable function and `discover()` a thin wrapper).
- [ ] **Step 2: Run** — FAIL.
- [ ] **Step 3: Implement** as specified (`discover_from` is the real logic).
- [ ] **Step 4: Run** — PASS.
- [ ] **Step 5: Commit** — `feat(core): app dirs and protected paths`.

---

### Task 4: FileSystem trait, RealFs and no-replace rename

**Files:**
- Create: `crates/dirust-core/src/fsops/{mod.rs,real.rs,noreplace.rs}`
- Test: `crates/dirust-core/tests/fs_real.rs`

**Interfaces:**
- Produces:
  - `#[derive(Debug, Clone, Copy, PartialEq, Eq)] pub enum EntryKind { File, Dir, Symlink, Other }`
  - ```rust
    pub trait FileSystem: Send + Sync {
        /// lstat: never follows symlinks.
        fn entry(&self, path: &Path) -> io::Result<(EntryKind, FileStamp)>;
        fn exists_no_follow(&self, path: &Path) -> io::Result<bool>;
        /// Single level; AlreadyExists if present.
        fn create_dir(&self, path: &Path) -> io::Result<()>;
        /// Atomic, never replaces: AlreadyExists if `to` exists, CrossesDevices across filesystems.
        fn rename_noreplace(&self, from: &Path, to: &Path) -> io::Result<()>;
        /// Creates `to` with create_new, copies bytes, permissions and mtime, fsyncs.
        fn copy_preserving(&self, from: &Path, to: &Path) -> io::Result<()>;
        fn hash_file(&self, path: &Path) -> io::Result<blake3::Hash>;
        fn remove_file(&self, path: &Path) -> io::Result<()>;
        /// rmdir: fails if not empty.
        fn remove_empty_dir(&self, path: &Path) -> io::Result<()>;
        /// Durably persist directory entries (Unix: open dir + sync_all; Windows: no-op, see WRITE_THROUGH).
        fn sync_dir(&self, path: &Path) -> io::Result<()>;
        fn canonicalize(&self, path: &Path) -> io::Result<PathBuf>;
    }
    ```
  - `pub struct RealFs;` implementing it. `hash_file` streams with a 64 KiB buffer (or `blake3::Hasher::update_reader`). mtime set via `std::fs::File::set_modified` (stable).
  - `noreplace::rename_noreplace(from: &Path, to: &Path) -> io::Result<()>`: Linux `rustix::fs::renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE)`; macOS `libc::renamex_np(.., libc::RENAME_EXCL)`; Windows `MoveFileExW(from, to, MOVEFILE_WRITE_THROUGH)` (never `REPLACE_EXISTING` or `COPY_ALLOWED`); both paths converted to `\\?\`-prefixed absolute paths with backslashes so long paths (> 260 chars) work; errors via `io::Error::last_os_error()` (std maps `ERROR_NOT_SAME_DEVICE` → `CrossesDevices`, `ERROR_ALREADY_EXISTS`/`ERROR_FILE_EXISTS` → `AlreadyExists`). If the primitive reports unsupported (`EINVAL`/`ENOSYS`/`ENOTSUP` on Linux, `ENOTSUP` on macOS) or on other Unixes: fallback `std::fs::hard_link(from, to)` then `remove_file(from)` (hard_link fails atomically if `to` exists). If the fallback is also unsupported, return `ErrorKind::Unsupported`. The fallback is its own `pub(crate) fn link_then_unlink(from, to) -> io::Result<()>` so it is tested directly; if the unlink fails, it removes the new link only after confirming (same dev+inode) that it points to the same file, otherwise leaves both and returns the error.

- [ ] **Step 1: Failing tests** `tests/fs_real.rs` (all in `tempfile::tempdir()`):
  - `noreplace_refuses_existing_target`: `a` = "A", `b` = "B" → `rename_noreplace(a,b)` is `AlreadyExists`; `b` still "B", `a` still exists.
  - `noreplace_moves_to_free_target`: `a` → `c` ok; `c` = "A", `a` gone.
  - `noreplace_is_case_insensitive_aware`: skip unless the temp dir is case-insensitive (probe: create `Probe`, check `probe` exists); `report.pdf` exists → renaming `x` to `Report.pdf` is `AlreadyExists`, original intact.
  - `entry_does_not_follow_symlinks` (`#[cfg(unix)]`): symlink `l -> a` → `EntryKind::Symlink`.
  - `copy_preserving_keeps_content_and_mtime_and_never_overwrites`: set source mtime to a fixed past time; copy → same bytes, `stamp.mtime_ns` equal; copying onto existing file → `AlreadyExists`, target untouched.
  - `remove_empty_dir_refuses_non_empty`: dir with a file → error; dir and file intact.
  - `link_then_unlink_refuses_existing_target` and `link_then_unlink_moves_file` (`#[cfg(unix)]`, call the fallback directly via a `#[doc(hidden)] pub` re-export under `test-util`).
  - `long_paths_work` (`#[cfg(windows)]`): rename within a dir whose path exceeds 300 chars.
  - `hash_matches_blake3`: 200 KiB of pseudo-random bytes → `hash_file == blake3::hash(bytes)`.
- [ ] **Step 2: Run** — FAIL.
- [ ] **Step 3: Implement** `mod.rs`, `real.rs`, `noreplace.rs` (target-gated deps in `crates/dirust-core/Cargo.toml`: `[target.'cfg(target_os = "linux")'.dependencies] rustix = { features = ["fs"] }`, macOS `libc`, Windows `windows-sys` with `Win32_Storage_FileSystem`, `Win32_Foundation`). `#[allow(unsafe_code)]` only on the FFI functions, each with `// SAFETY:`.
- [ ] **Step 4: Run** — PASS locally; CI matrix will cover macOS/Windows.
- [ ] **Step 5: Commit** — `feat(core): filesystem layer with atomic no-replace rename`.

---

### Task 5: Verified move (rename or cross-device copy) and FaultyFs

**Files:**
- Create: `crates/dirust-core/src/fsops/{mover.rs,faulty.rs}`
- Modify: `crates/dirust-core/Cargo.toml` (feature `test-util = []`), `src/fsops/mod.rs` (export `faulty` under `#[cfg(any(test, feature = "test-util"))]`)
- Test: `crates/dirust-core/tests/fs_mover.rs` (`required-features = ["test-util"]`; CI already runs `--all-features`)

**Interfaces:**
- Consumes: `FileSystem`, `RealFs` (Task 4), `FileStamp` (Task 2).
- Produces:
  - `pub fn move_file(fs: &dyn FileSystem, from: &Path, to: &Path, temp_name: &OsStr) -> Result<MoveOutcome, MoveError>` (`temp_name` from `temp_name_for(op, seq)`, Task 2).
  - `pub enum MoveOutcome { Renamed, CopiedAcrossDevices }` (both carry nothing else; caller re-stats `to` for the after-stamp).
  - `#[derive(thiserror::Error)] pub enum MoveError { #[error("destination exists")] AlreadyExists, #[error("copy verification failed")] VerifyFailed, #[error(transparent)] Io(#[from] io::Error) }`.
  - Algorithm: `rename_noreplace(from,to)` → `AlreadyExists` ⇒ `MoveError::AlreadyExists`; `CrossesDevices` ⇒ `copy_preserving(from,tmp)` → `hash_file(from) == hash_file(tmp)` else remove tmp, `VerifyFailed` → `rename_noreplace(tmp,to)` (on `AlreadyExists` remove tmp, return `AlreadyExists`) → `sync_dir(to.parent())` → `remove_file(from)`. The source is removed only after the destination entry is durable. Any error after tmp creation removes tmp before returning.
  - `pub struct FaultyFs<F: FileSystem> { inner: F, faults: Mutex<Vec<Fault>> }` with `FaultyFs::new(inner)` and `fn inject(&self, fault: Fault)`; `pub enum Fault { RenameCrossesDevices { from: PathBuf }, RenameUnsupported, CorruptCopy, FailOp { op: FsOp, path: PathBuf, kind: io::ErrorKind } }`, `pub enum FsOp { Entry, CreateDir, Rename, Copy, Hash, RemoveFile, RemoveDir, SyncDir, Canonicalize }`. Faults match by exact path; `CorruptCopy` flips one byte after copying.

- [ ] **Step 1: Failing tests** `tests/fs_mover.rs`:
  - `same_device_move_renames`: → `Renamed`, content at `to`, `from` gone.
  - `cross_device_move_copies_verifies_and_preserves_mtime`: inject `RenameCrossesDevices{from}` → `CopiedAcrossDevices`; `to` has same bytes and mtime as original; `from` gone; no entry in the dir starts with `TEMP_PREFIX`.
  - `dir_sync_failure_keeps_source`: cross-device + `FailOp{SyncDir, to.parent()}` → `Io` error; `from` intact.
  - `corrupt_copy_keeps_original`: inject `RenameCrossesDevices` + `CorruptCopy` → `VerifyFailed`; `from` intact, `to` absent, no temp left.
  - `existing_destination_is_never_replaced`: `to` exists → `AlreadyExists`, both files unchanged; same with cross-device fault (exercise the final rename path) → no temp left.
  - `remove_failure_after_copy_reports_error_and_keeps_both`: cross-device + `FailOp{RemoveFile, from}` → `Io` error; `to` complete and verified, `from` still present (no data lost; duplicate is acceptable and reported).
- [ ] **Step 2: Run** `cargo test -p dirust-core --all-features --test fs_mover` — FAIL.
- [ ] **Step 3: Implement** `mover.rs` and `faulty.rs`.
- [ ] **Step 4: Run** — PASS.
- [ ] **Step 5: Commit** — `feat(core): verified cross-device move and fault-injection fs`.

---

### Task 6: Journal, schema and apply lock

**Files:**
- Create: `crates/dirust-core/src/journal/{mod.rs,schema.rs,lock.rs}`, `crates/dirust-core/src/session.rs`
- Test: `crates/dirust-core/tests/journal.rs`

**Interfaces:**
- Consumes: `Plan`, `Action`, `FileStamp`, `OperationKind` (Task 2).
- Produces:
  - `pub struct OperationId(pub i64)`, `pub struct ActionId(pub i64)` (Copy, serde transparent).
  - `#[serde(rename_all="snake_case")] pub enum OperationStatus { Running, Completed, Partial, Stopped, Cancelled }`; `pub enum ActionStatus { Pending, Done, Failed, Skipped, Unrecoverable }`.
  - `pub struct OperationRecord { pub id: OperationId, pub kind: OperationKind, pub created_at_ns: i64, pub status: OperationStatus, pub roots: Vec<PathBuf>, pub dest: Option<PathBuf>, pub undo_of: Option<OperationId>, pub undone_by: Option<OperationId>, pub action_count: usize }` (Serialize).
  - `pub struct ActionRecord { pub id: ActionId, pub operation: OperationId, pub seq: u32, pub action: Action, pub status: ActionStatus, pub after: Option<FileStamp>, pub reason: Option<String> }`.
  - `Journal::open(path: &Path) -> Result<Journal, JournalError>` (creates parent dirs; `PRAGMA journal_mode=WAL`, `synchronous=FULL`, `foreign_keys=ON`, `busy_timeout=2000`; runs migrations inside `BEGIN IMMEDIATE`, re-reading `user_version` inside the transaction), `Journal::open_in_memory()`. Only `Session` opens it for writing outside tests.
  - `Journal::open_read_only(path: &Path) -> Result<Option<Journal>, JournalError>` (`SQLITE_OPEN_READ_ONLY`, no migrations; `None` if the file doesn't exist) for `history`.
  - `begin_operation(&mut self, plan: &Plan) -> Result<OperationId>`; `record_pending(&mut self, op: OperationId, seq: u32, action: &Action) -> Result<ActionId>`; `mark_done(&mut self, id: ActionId, after: Option<FileStamp>)`; `mark_failed(&mut self, id, reason: &str)`; `mark_skipped(&mut self, id, reason: &str)`; `finish_operation(&mut self, op, status: OperationStatus)`; `set_undone_by(&mut self, op, by: OperationId)`.
  - Queries: `list_operations(&self, limit: usize) -> Result<Vec<OperationRecord>>` (newest first); `operation(&self, op) -> Result<Option<OperationRecord>>`; `actions(&self, op) -> Result<Vec<ActionRecord>>` (by `seq`); `pending_actions(&self) -> Result<Vec<ActionRecord>>`; `latest_undoable(&self) -> Result<Option<OperationId>>` (newest with `kind != undo`, `undone_by IS NULL`, at least one `done` action); `reversed_actions(&self, target: OperationId) -> Result<Vec<Action>>` = the original actions of `target` already reversed by `Done` actions of earlier undo operations with `undo_of = target` (computed by inverting those undo actions).
  - `#[derive(thiserror::Error)] pub enum JournalError { #[error("journal unavailable: {0}")] Unavailable(String), #[error("journal schema is newer than this dirust ({0})")] TooNew(i64), #[error(transparent)] Sql(#[from] rusqlite::Error), #[error(transparent)] Codec(#[from] serde_json::Error) }`. `open` maps "not a database", permission and read-only errors to `Unavailable`.
  - Schema (via `PRAGMA user_version`, version 1): `operations(id INTEGER PRIMARY KEY, kind TEXT NOT NULL, created_at_ns INTEGER NOT NULL, status TEXT NOT NULL, roots_json TEXT NOT NULL, dest_json TEXT, undo_of INTEGER REFERENCES operations(id), undone_by INTEGER REFERENCES operations(id))`; `actions(id INTEGER PRIMARY KEY, operation_id INTEGER NOT NULL REFERENCES operations(id), seq INTEGER NOT NULL, action_json TEXT NOT NULL, status TEXT NOT NULL, after_size INTEGER, after_mtime_ns INTEGER, reason TEXT, UNIQUE(operation_id, seq))`. Paths inside JSON use the Task 2 codec, so non-UTF-8 paths survive.
  - Test hook (`feature = "test-util"`): `Journal::fail_writes_after(&mut self, n: usize)` → the (n+1)-th write returns `JournalError::Unavailable("injected")`.
  - `journal::lock::ApplyLock::acquire(path: &Path) -> Result<ApplyLock, LockError>` using `std::fs::File::try_lock` (exclusive); `LockError::Busy` when held elsewhere; released on drop.
  - `session::Session` (`src/session.rs`): `Session::open(dirs: &AppDirs, fs: &dyn FileSystem) -> Result<Session, SessionError>` and `Session::open_at(lock_path: &Path, journal_path: &Path, fs: &dyn FileSystem)`: acquire `ApplyLock` **first**, then `Journal::open`. (Task 9 adds reconciliation as the third step.) Accessors `journal(&self) -> &Journal`, `journal_mut(&mut self) -> &mut Journal`. `SessionError::{Locked, Journal(JournalError)}`.

- [ ] **Step 1: Failing tests** `tests/journal.rs`:
  - `open_creates_missing_parent_dirs`: `tmp/a/b/journal.db` → ok, file exists.
  - `uses_wal_mode`: `PRAGMA journal_mode` on a second connection → `"wal"`.
  - `operation_and_action_lifecycle`: begin → pending (seq 0, 1) → done(0, after stamp) / skipped(1, "conflict") → finish(Partial) → `actions(op)` statuses `[Done, Skipped]`, after stamp preserved, reason `"conflict"`.
  - `list_operations_newest_first_with_limit`: 3 ops, `limit 2` → ids `[3, 2]`.
  - `pending_actions_only_returns_pending`.
  - `garbage_file_is_unavailable`: write 4 KiB of junk to `journal.db` → `JournalError::Unavailable`.
  - `reopening_is_idempotent`: open, close, open → ok, data intact, `user_version == 1`.
  - `newer_schema_is_refused`: set `user_version = 99` → `TooNew(99)`.
  - `non_utf8_paths_survive` (`#[cfg(unix)]`).
  - `read_only_open_works_on_read_only_db` (`#[cfg(unix)]`): chmod the db and its dir read-only → `open_read_only` lists operations; missing file → `Ok(None)`.
  - `session_takes_lock_before_journal`: hold `ApplyLock` on the lock path, then `Session::open_at` → `SessionError::Locked`, and the journal file was not created.
  - `apply_lock_is_exclusive`: first acquire ok; second → `LockError::Busy`; after drop, acquire ok.
- [ ] **Step 2: Run** — FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** — PASS.
- [ ] **Step 5: Commit** — `feat(core): sqlite write-ahead journal and apply lock`.

---

### Task 7: Plan re-validation

**Files:**
- Create: `crates/dirust-core/src/execute/validate.rs` (and `execute/mod.rs` stub exporting it)
- Test: `crates/dirust-core/tests/validate.rs`

**Interfaces:**
- Consumes: `Plan`, `Action` (Task 2); `ProtectedPaths`, `check_normalized_absolute`, `is_within` (Task 3); `Journal::actions`, `Journal::operation` (Task 6).
- Produces:
  - `pub fn validate(plan: &Plan, protected: &ProtectedPaths, journal: &Journal, fs: &dyn FileSystem) -> Result<(), ValidationError>`.
  - `#[derive(thiserror::Error, Debug, PartialEq)] pub enum ValidationError` with variants (each carrying the offending `seq: u32` and/or `path: PathBuf`): `UnsupportedVersion(u32)`, `MissingRoot`, `MissingDest`, `NotAbsolute`, `NotNormalized`, `Protected`, `OutsideRoot`, `OutsideDest`, `SelfMove`, `DuplicateSource`, `DuplicateTarget`, `ActionNotAllowed { seq, kind: OperationKind }`, `UndoTargetMissing`, `AlreadyUndone`, `NotAnInverse { seq }`, `InTempDir`, `Unresolvable { path, error: String }`.
  - Rules: all paths absolute + normalized + not protected. **Real-path checks:** canonicalize the roots and `dest` (or their nearest existing ancestor, re-appending the missing tail), and for every action the nearest existing ancestor of each path; protected/within checks run on both the textual and the resolved paths, so a symlinked intermediate directory pointing outside root/dest (or into a protected path) is rejected. Temp-path rule (Global Constraints) → `InTempDir`. `Organize`: exactly one root, `dest` present; `Move.from` within root, `Move.to` within dest; `CreateDir` within dest; `RemoveEmptyDir` **strictly** within root (never the root itself); `from != to`; no two moves share a `from` or a `to`. `Undo`: `undo_of` present and found (`UndoTargetMissing`), not already undone (`AlreadyUndone`); the plan's actions, in order, must equal the inverse sequence of that operation's `Done` actions minus `reversed_actions(target)`, *in reverse* (`Move{a→b}` ⇄ `Move{b→a}` with stamp = journaled after-stamp, `CreateDir(p)` ⇄ `RemoveEmptyDir(p)`); a subset in the same relative order is allowed (dropping already-conflicting items is fine), anything else is `NotAnInverse`.

- [ ] **Step 1: Failing tests** `tests/validate.rs` (helper `organize_plan(root, dest, actions)`; protected built with fake home):
  - `valid_organize_plan_passes`.
  - `move_outside_dest_is_rejected` → `OutsideDest`; `source_outside_root_is_rejected` → `OutsideRoot`.
  - `relative_and_dotdot_paths_are_rejected` → `NotAbsolute`, `NotNormalized`.
  - `protected_targets_are_rejected`: move into `/etc/x` with dest `/etc` → `Protected`.
  - `rejects_duplicate_sources_and_self_moves` → `DuplicateSource`, `DuplicateTarget`, `SelfMove`.
  - `remove_dir_outside_root_is_rejected` → `OutsideRoot`; `remove_root_itself_is_rejected` → `OutsideRoot`.
  - `symlinked_intermediate_dir_is_rejected` (`#[cfg(unix)]`): `dest/link -> <outside dir>`, move to `dest/link/x` → `OutsideDest`.
  - `moving_into_os_temp_from_outside_is_rejected`: root outside temp dir, dest inside `std::env::temp_dir()` → `InTempDir` (build the root under a non-temp test dir, e.g. `target/test-roots/`).
  - `already_undone_target_is_rejected` → `AlreadyUndone`.
  - `undo_must_mirror_the_journal`: journal an organize op with done `CreateDir(d)`, `Move(a→d/a)`; plan `[Move(d/a→a), RemoveEmptyDir(d)]` passes; plan `[Move(d/a→/home/ana/elsewhere)]` → `NotAnInverse`; `undo_of` unknown → `UndoTargetMissing`.
- [ ] **Step 2: Run** — FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** — PASS.
- [ ] **Step 5: Commit** — `feat(core): re-validate plans by operation kind`.

---

### Task 8: Executor with failure policy, progress and cancellation

**Files:**
- Create: `crates/dirust-core/src/progress.rs`
- Modify: `crates/dirust-core/src/execute/mod.rs`
- Test: `crates/dirust-core/tests/execute.rs`

**Interfaces:**
- Consumes: Tasks 2–7.
- Produces:
  - `pub trait ProgressSink: Sync { fn on_event(&self, event: Event<'_>); }`, `pub enum Event<'a> { Started { total: usize }, ActionStarted { seq: u32, action: &'a Action }, ActionFinished { seq: u32, outcome: &'a ActionOutcome }, Finished }`, `pub struct NoProgress;`.
  - `#[derive(Clone, Default)] pub struct CancelToken(Arc<AtomicBool>)` with `cancel(&self)`, `is_cancelled(&self) -> bool`.
  - `pub struct ApplyContext<'a> { pub fs: &'a dyn FileSystem, pub session: &'a mut Session, pub protected: &'a ProtectedPaths, pub progress: &'a dyn ProgressSink, pub cancel: &'a CancelToken }` (holding a `Session` proves the apply lock is held).
  - `pub fn apply(plan: &Plan, ctx: ApplyContext<'_>) -> Result<ApplyReport, ApplyError>`.
  - `#[derive(Serialize)] pub struct ApplyReport { pub operation: OperationId, pub status: OperationStatus, pub outcomes: Vec<ActionOutcome> }`, `#[derive(Serialize)] #[serde(tag="status", rename_all="snake_case")] pub enum ActionOutcome { Done { seq: u32 }, Unchanged { seq: u32 }, Skipped { seq: u32, reason: SkipReason }, Failed { seq: u32, error: String } }`, `#[serde(rename_all="snake_case")] pub enum SkipReason { DestinationExists, SourceMissing, SourceChanged, NotARegularFile, DirNotEmpty, VerifyFailed }`.
  - `#[derive(thiserror::Error)] pub enum ApplyError { Invalid(#[from] ValidationError), StalePlan { path: PathBuf }, Journal(#[from] JournalError) }` — returned only when **nothing** was applied, or for a journal failure (which stops immediately; the report so far is lost to the caller but recorded in the journal).
  - Algorithm:
    1. `validate`.
    2. Freshness: for `Organize`, every `Move.from` must exist, be `EntryKind::File`, and match `stamp` → else `StalePlan` (nothing written). For `Undo`, mismatches are per-action skips (`SourceChanged`/`SourceMissing`), not errors.
    3. `begin_operation`, emit `Started`.
    4. For each action: if cancelled → stop with `Cancelled`. `record_pending` → perform → `mark_done(after)` / `mark_skipped` / `mark_failed`.
       - `CreateDir`: lstat **before** `record_pending`; already an existing real dir (`EntryKind::Dir`, not a symlink) ⇒ `Unchanged` (journal status `Skipped`, reason `"already_existed"`, so undo never removes a dir it didn't create; does **not** make the run `Partial`); a symlink or file at the path, or any other error ⇒ `Failed` and **stop** (`Stopped`).
       - `Move`: re-check `entry(from)` is a `File` with the planned stamp right before moving (else skip `SourceChanged`/`SourceMissing`/`NotARegularFile`); `move_file(…, &temp_name_for(op, seq))`; `AlreadyExists` ⇒ skip `DestinationExists`; `VerifyFailed` ⇒ skip `VerifyFailed`; other io ⇒ `Failed`, continue. After-stamp = `entry(to)`.
       - `RemoveEmptyDir`: not empty ⇒ skip `DirNotEmpty`; already missing ⇒ `Unchanged` (journal `Skipped`, reason `"already_absent"`); other io ⇒ `Failed`, continue.
       - Any `JournalError` ⇒ return `Err(ApplyError::Journal)` immediately.
    5. Final status: `Cancelled` if cancelled, else `Stopped` if stopped, else `Partial` if any skip/fail, else `Completed`. `finish_operation`. If `kind == Undo` and, after this run, every `Done` action of the target is in `reversed_actions(target)`, `set_undone_by(undo_of, op)` (so a Partial undo can be finished by a later undo).

- [ ] **Step 1: Failing tests** `tests/execute.rs` (features `test-util`; helper builds a temp tree `root/{a.txt,b.jpg}` and an organize plan into `root/sorted/...`; `CountingProgress` sink):
  - `existing_dir_is_unchanged_not_partial`: pre-create `sorted/` → its `CreateDir` outcome is `Unchanged`, run status `Completed`; after undo, `sorted/` still exists.
  - `happy_path_moves_and_journals_everything`: status `Completed`; files at targets; journal statuses all `Done`; progress saw `2 + 2×actions` events.
  - `stale_plan_is_refused_before_touching_disk`: modify `a.txt` after planning → `Err(StalePlan{path: a.txt})`; nothing moved; `list_operations` empty.
  - `existing_destination_is_skipped_and_reported`: pre-create target of `a.txt` → status `Partial`; outcome `Skipped{DestinationExists}`; `b.jpg` still moved; pre-existing target untouched.
  - `create_dir_failure_stops_the_plan`: inject `FailOp{CreateDir, sorted}` → status `Stopped`; no files moved; later actions have no journal rows.
  - `journal_failure_stops_immediately`: `fail_writes_after(3)` → `Err(ApplyError::Journal)`; every file is either at its source or at its target (never missing).
  - `symlink_source_is_never_moved` (`#[cfg(unix)]`): plan stamp taken from a regular file later swapped for a symlink with the same name → organize freshness fails with `StalePlan` (kind changed).
  - `cancel_mid_apply_then_undo_restores_tree`: a `ProgressSink` that calls `cancel()` after the first `ActionFinished` → status `Cancelled`, exactly one action applied; `build_undo_plan` + `apply` (Task 9) restore the original tree. *(Write this test in Task 9 once `build_undo_plan` exists; add it to `tests/execute.rs` there.)*
- [ ] **Step 2: Run** — FAIL.
- [ ] **Step 3: Implement** `progress.rs` and `apply`.
- [ ] **Step 4: Run** — PASS.
- [ ] **Step 5: Commit** — `feat(core): journaled executor with failure policy and cancellation`.

---

### Task 9: Crash reconciliation and undo

**Files:**
- Create: `crates/dirust-core/src/journal/reconcile.rs`, `crates/dirust-core/src/undo.rs`
- Modify: `crates/dirust-core/tests/execute.rs` (add the cancel test from Task 8)
- Test: `crates/dirust-core/tests/undo.rs`, `crates/dirust-core/tests/reconcile.rs`

**Interfaces:**
- Consumes: Tasks 2–8.
- Produces:
  - `pub fn reconcile(journal: &mut Journal, fs: &dyn FileSystem) -> Result<Vec<Reconciled>, JournalError>` — called only from `Session::open`, after the lock and journal (so it never touches a live apply). `#[derive(Serialize)] pub struct Reconciled { pub action: ActionId, pub resolved_to: ActionStatus, pub note: &'static str }` (`ActionStatus` derives `Serialize`, snake_case). Rules for each `Pending` row:
    - `Move{from,to,stamp}`: `from` absent and `to` a regular file matching `stamp.size` **and** `stamp.mtime_ns` (±2 s for FAT/exFAT) ⇒ `Done` (after = `entry(to)`); `from` absent and `to` mismatching/missing/not a file ⇒ `Failed`, note `"to_mismatch"` or `"both_missing"`; `from` present and `to` absent ⇒ `Failed`; both present ⇒ `Failed`, note `"both_present"`. In every case, if `from` is still present, remove `to.parent()/temp_name_for(op, seq)` if it exists (exactly that file, nothing else).
    - `CreateDir(p)`: real dir exists ⇒ `Done` (safe: pre-existing dirs never get a pending row, Task 8), else `Failed`.
    - `RemoveEmptyDir(p)`: absent ⇒ `Done`, else `Failed`.
    - Any operation still `Running` with no pending rows left becomes `Stopped`.
  - `Session::open`/`open_at` gain step 3: `reconcile`, stored as `Session::reconciled(&self) -> &[Reconciled]`.
  - `pub fn build_undo_plan(journal: &Journal, target: Option<OperationId>) -> Result<Plan, UndoError>`: target = given or `latest_undoable`; inverts its `Done` actions **minus `reversed_actions(target)`** in reverse `seq` order (none left ⇒ `AlreadyUndone`) (see Task 7 rules; `Move` stamp = journaled after-stamp); `kind = Undo`, `undo_of = Some(target)`, `roots`/`dest` swapped from the original. `#[derive(thiserror::Error)] pub enum UndoError { NothingToUndo, NotFound(OperationId), AlreadyUndone(OperationId), IsUndo(OperationId), Journal(#[from] JournalError) }`.

- [ ] **Step 1: Failing tests**
  - `tests/reconcile.rs`: `pending_move_completed_on_disk_becomes_done`; `pending_move_not_started_becomes_failed_and_temp_is_removed` (create `temp_name_for(op, seq)` next to `to`; an unrelated `.dirust-tmp-9-9` stays); `same_size_different_mtime_is_to_mismatch`; `crash_after_hardlink_is_both_present` (`#[cfg(unix)]`, hard link `from`→`to`); `crash_mid_cross_device_copy_removes_temp`; `pending_create_dir_existing_becomes_done`; `running_operation_becomes_stopped`.
  - `tests/undo.rs`:
    - `undo_restores_original_tree_exactly`: snapshot `(relative path, bytes, mtime)` of a tree, organize, undo → identical snapshot, created dirs gone; original op `undone_by` set.
    - `undo_skips_occupied_original_path`: after organize, create a new `root/a.txt` → undo status `Partial`, `Skipped{DestinationExists}`; both files intact; original op not marked undone.
    - `undo_skips_modified_file`: modify a moved file → `Skipped{SourceChanged}`, file left where it is.
    - `partial_undo_can_be_finished_later`: undo blocked by an occupied path → `Partial`; remove the blocker; undo again → `Completed`, only the remaining action applied, original op now `undone_by`.
    - `same_undo_plan_cannot_be_applied_twice`: apply an undo plan, apply the same plan again → `ApplyError::Invalid(AlreadyUndone)`.
    - `nothing_to_undo_on_empty_journal` → `UndoError::NothingToUndo`; `already_undone_is_reported` → `AlreadyUndone`; `undo_of_an_undo_is_refused` → `IsUndo`.
  - `tests/execute.rs`: `cancel_mid_apply_then_undo_restores_tree` (from Task 8).
- [ ] **Step 2: Run** — FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** — PASS.
- [ ] **Step 5: Commit** — `feat(core): crash reconciliation and undo`.

---

### Task 10: CLI — output, exit codes, `apply`, `history`, `undo`

**Files:**
- Create: `crates/dirust-cli/src/{cli.rs,output.rs,exit.rs,confirm.rs,commands/mod.rs,commands/apply.rs,commands/history.rs,commands/undo.rs}`
- Modify: `crates/dirust-cli/src/main.rs`
- Test: `crates/dirust-cli/tests/cli_engine.rs`

**Interfaces:**
- Consumes: the public `dirust-core` API from Tasks 2–9.
- Produces:
  - Global flags: `--json`, `--quiet`, `--no-color`, `-v` (count), `--no-input`. Subcommands: `apply <PLAN> [--yes]`, `history [--limit N (default 20)]`, `undo [ID] [--dry-run] [--plan-out FILE] [--yes]`.
  - `exit::ExitStatus { Success = 0, Error = 1, Usage = 2, ConfirmationRequired = 3, Partial = 4 }`; `main` returns `std::process::ExitCode`. Parse with `Cli::try_parse()`; on error, if the raw args contain `--json`, print a `usage_error` envelope (message = clap's rendered error without ANSI) on stdout, else clap's normal output; exit 2 either way (`--help`/`--version` stay plain text, exit 0).
  - JSON envelope (stdout, one document): success `{"ok": true, "command": "<name>", "data": {...}}`; error `{"ok": false, "command": "<name>", "error": {"code": "<code>", "message": "<english text>", "details": {...}}}`. Error codes: `usage_error`, `invalid_plan`, `plan_rejected` (ValidationError, details include `seq`/`path`/`reason`), `stale_plan`, `confirmation_required`, `journal_unavailable`, `journal_too_new`, `apply_locked`, `nothing_to_undo`, `not_found`, `already_undone`, `is_undo`, `io_error`. Every core error variant maps to exactly one code (exhaustive `match`, no wildcard arm). `apply`/`undo` data = `ApplyReport`; `history` data = `{"operations": [OperationRecord…]}`; `undo --dry-run` data = `{"plan": Plan}`.
  - Startup for `apply`/`undo` (including `--dry-run`, which also needs a consistent journal): `AppDirs::discover` → `Session::open` (lock → journal → reconcile; print reconciled items on stderr in human mode; include `"reconciled": [...]` in JSON data) → build/validate/apply. `history` uses `Journal::open_read_only` and takes no lock (missing journal → empty list). Install a Ctrl+C handler that calls `CancelToken::cancel` *(design call: add `ctrlc` crate)*.
  - Approval (`confirm.rs`): plan non-destructive (always in M1) → approved if `--yes`; else if stdin and stdout are terminals and not `--no-input` → show `PlanSummary` and ask `Apply N actions? [y/N]` — prompt and summary on **stderr**, never stdout (keeps `--json` stdout clean); else → `confirmation_required`, exit 3, nothing applied.
  - Exit mapping: `Completed` → 0; `Partial`/`Cancelled` → 4; `Stopped` or any error → 1; confirmation missing → 3.
  - Human output: one-line summary per outcome kind plus a list of skipped files with reasons; progress to stderr only when stderr is a terminal and not `--quiet`.

- [ ] **Step 1: Failing tests** `tests/cli_engine.rs` (each test sets `DIRUST_DATA_DIR`/`DIRUST_CONFIG_DIR` to its own temp dir; helper writes an organize plan JSON for a temp tree):
  - `apply_with_yes_and_json_moves_files`: exit 0; stdout parses; `ok == true`; `data.status == "completed"`; files moved.
  - `apply_without_yes_and_without_tty_needs_confirmation`: exit 3; `error.code == "confirmation_required"`; nothing moved.
  - `invalid_plan_json_is_reported`: exit 1, `invalid_plan`.
  - `tampered_plan_is_rejected`: move target outside `dest` → exit 1, `plan_rejected`, `details.seq == 0`.
  - `partial_apply_exits_4`: pre-existing target → exit 4, `data.status == "partial"`.
  - `history_lists_operations_as_json`: after one apply → `data.operations.len() == 1`, `kind == "organize"`.
  - `undo_dry_run_changes_nothing_and_prints_plan`: `data.plan.kind == "undo"`; files still at targets.
  - `undo_plan_out_then_apply_restores`: `undo --plan-out f.json --json` writes file, nothing changed; `apply f.json --yes` → exit 0; originals back.
  - `undo_with_yes_restores`; `undo_on_empty_history_is_nothing_to_undo`: exit 1, `nothing_to_undo`.
  - `every_error_path_emits_exactly_one_json_document`: run each failing invocation above with `--json`; stdout parses as a single `serde_json::Value` (no trailing data), `ok == false`.
  - `filenames_starting_with_dash_work`: a file named `-rf.txt` in the test's temp root applies correctly.
  - `bad_flag_with_json_is_one_json_document`: `dirust --json apply --bogus` → exit 2, stdout one JSON doc with `error.code == "usage_error"`.
  - `second_apply_while_locked_changes_nothing`: test holds `ApplyLock` on the data dir's lock path, runs `dirust apply … --yes --json` → exit 1, `apply_locked`; journal rows and files unchanged, no temp files.
- [ ] **Step 2: Run** — FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `cargo test --workspace --all-features` — PASS; clippy and fmt clean.
- [ ] **Step 5: Commit** — `feat(cli): apply, history and undo with json output and exit codes`.

---

### Task 11: Adversarial audit pass

Performed by the **auditor agent** (not the implementer), per the user's requirement and spec §12. The auditor reads the spec, this plan and the code, then writes tests whose goal is to break M1. Failing tests are bugs: the implementer fixes the code (never weakens the test without the auditor agreeing and a note in the commit).

**Files:**
- Create: `crates/dirust-core/tests/audit_*.rs`, `crates/dirust-cli/tests/audit_*.rs`, `crates/dirust-core/tests/proptest-regressions/` (committed)

**Minimum coverage the auditor must add:**
- [ ] **Property tests** (`proptest`, ≥256 cases each): random trees (nested dirs, random names incl. Unicode NFC/NFD, spaces, leading dashes, trailing dots on non-Windows, long names up to 255 bytes) + random valid organize plans:
  - `apply_never_loses_a_file`: multiset of `blake3` hashes under the root is identical before and after apply, with random `FaultyFs` faults injected.
  - `apply_then_undo_is_identity`: tree snapshot equal after apply + undo when no faults are injected.
  - `targets_never_escape_dest`: every validated plan's targets are within `dest`.
- [ ] **Filesystem hostility:** invalid UTF-8 names (Unix); read-only source dir (move fails → `Failed`, file intact); destination dir removed between plan and apply; symlink loops and symlinks pointing outside the root inside a plan; very long absolute paths (> 260 chars on Windows); case-only collisions on case-insensitive volumes.
- [ ] **Journal hostility:** journal file locked by another process during `apply` (`journal_unavailable` or `apply_locked`, nothing moved); journal deleted mid-session; two concurrent `dirust apply` processes on the same data dir (exactly one proceeds); `dirust undo` started while an `apply` is running never alters the running apply's rows or temp files.
- [ ] **Durability ordering:** with `FaultyFs`, assert the cross-device sequence is copy → hash → rename → `sync_dir` → remove source (record calls in order).
- [ ] **CLI contract:** for every subcommand and error path with `--json`, stdout is exactly one valid JSON document and the exit code matches the table; `--no-input` never blocks (run with a closed stdin and a 10 s timeout).
- [ ] **Regex audit:** `grep -rn "regex" crates/` returns nothing (M1 has none); recorded as a test-free check in the audit report.
- [ ] **Run** `cargo test --workspace --all-features` — all audit tests PASS after fixes.
- [ ] **Commit** — `test: adversarial audit suite for core engine`.

---

### Finishing M1

- [ ] `cargo fmt --check`, `cargo clippy --workspace --all-targets --all-features -- -D warnings`, `cargo test --workspace --all-features` all clean.
- [ ] Push `feature/core-engine` (`git push -u origin feature/core-engine`) and open a PR to `develop` as `GeneralErdon`; CI green on all three OSes before merge. Merging is the user's call.
