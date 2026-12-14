# dirust — Directory organizer & cleaner (MVP design)

> Date: 2026-12-14 · Status: approved by the user (2026-12-14)
> Repo: https://github.com/GeneralErdon/dirust (MIT) · Branching: gitflow (`master`, `develop`, `feature/*`)
> Name: **`dirust`** (DIR + Rust). Binary `dirust`, crates `dirust-core` / `dirust-cli`. Name is free on crates.io as of 2026-12-14.

## 1. Intent and why

A **Rust** tool to tidy and clean personal folders (Downloads, Documents, Photos…). It organizes files with configurable templates, finds duplicates, shows where disk space goes, cleans OS caches and temp files, and keeps a journal so any change can be **undone**.

- **Who for:** first the author's personal use, and a public portfolio piece (GitHub user `GeneralErdon`). If others find it useful, great.
- **Why this shape:** it starts as a CLI. A **Tauri** desktop UI for less technical users comes later, so the engine must be fully separated from any interface from day one.
- **Two audiences for the CLI:** humans (interactive assistant, readable output, colors) **and AI agents** (predictable commands, JSON output, never blocks waiting for input). An AI should be able to organize folders or write templates by driving `dirust` the way it drives `grep` today.

## 2. Goals, non-goals, anti-goals

### MVP goals
1. **Organize** a directory with a template (built-in or user-made) into a destination directory, with a preview (plan) before anything changes.
2. **Duplicates:** find them by content, choose which copy to keep, send the rest to the **trash** after manual confirmation.
3. **Disk usage:** see what takes space (largest folders/files, breakdown by category).
4. **Quick clean** of known caches and temp files per OS (**permanent delete**, see §9).
5. **Journal and undo:** every applied operation is recorded in SQLite and can be reverted (except permanent deletes).
6. **Templates** as editable TOML files, with commands to list, show, create and validate them.
7. **Localization:** English by default, Spanish supported (CLI messages and template folder/month names).
8. **Releases** via GitHub Actions with downloadable binaries per platform.

### Non-goals (for now)
- The Tauri UI (only the boundary is prepared).
- Background folder watching or scheduled runs.
- Automatic grouping of photos by GPS/"trip" (the trip/event name is a user-supplied variable).
- Full-screen TUI; disk usage is shown as a table/tree with bars.
- "Similar" duplicates (resized photos, re-encodes). Only byte-identical content.

### Anti-goals (failure even if it "works")
- **Losing or deleting a file the user did not explicitly approve.**
- An AI or script sending files to the trash, or permanently deleting anything, without a human typing the confirmation PIN.
- Business logic living inside the CLI so it has to be rewritten for Tauri.
- Being slow on large folders (tens/hundreds of thousands of files) or loading whole files into memory.
- Non-idiomatic code: needless `.clone()`, `unwrap()` on user-facing paths, abstraction for its own sake.
- Fragile hand-rolled regexes for parsing templates, globs or paths.

## 3. Constraints and user decisions

- **Idiomatic, efficient Rust:** borrow (`&Path`, `&str`) instead of cloning; owned `PathBuf`/`String` only where ownership is needed; `Arc` only when sharing across threads; streaming reads with fixed buffers.
- **Keep it current:** latest stable Rust (1.99.1 today), edition 2024, dependencies kept up to date by a bot.
- **Everything in English:** code, identifiers, comments, docs, commit messages, CLI default language. Spanish is a supported locale.
- **Duplicates and documents → trash.** Never a permanent delete.
- **Cache/temp cleanup → permanent delete.** Trashing cache frees no space.
- **Manual approval for anything destructive (`Trash` or `Delete`):** always shows what will be affected and requires the user to type a short random **PIN** shown on screen (e.g. `Type 4821 to confirm`). Both the PIN and its prompt go **only** to the controlling terminal (`/dev/tty`, `CONIN$`), never to stdout/stderr, regardless of `--json` or redirections. It is attempted only if the controlling terminal opens and `--no-input` is not set, and it times out after 120 s. `--yes` **never** covers destructive actions. If no controlling terminal is available, `--no-input` is set, or the prompt times out, the command exits with code `3` ("confirmation required"), applies nothing, and stores the plan as a **pending approval** (id printed, and included in `--json`). The user then runs `dirust approve [id]` in their own terminal, which shows the summary, asks for the PIN and applies it (after the usual re-validation). `dirust pending` lists pending approvals; they expire after 24 h. This is a deliberate speed bump, not an absolute guarantee against an agent that controls a terminal.
- **Configurable auto-approve** for non-destructive actions (create dir, move, rename, remove empty dir): `auto_approve` in config, default `false`. `--yes` approves a single run.
- **macOS:** restoring from the trash is not reliable. On macOS, warn before any trash action that this step won't be undoable (moves still are).
- **Effective file date:** metadata first (EXIF `DateTimeOriginal` for photos; video/document metadata where feasible), then filesystem creation time, then modification time.
- **Destination directory:** given with `--dest`; defaults to the source directory.
- **OS-specific cache/temp paths** (Linux, Windows, macOS).
- **No repository yet:** nothing is created or pushed until the user says so.

## 4. Approaches considered

| Approach | What it is | Trade-off |
|---|---|---|
| **A) Engine as a library + thin interfaces** ✅ | Workspace with `dirust-core` (library, no terminal I/O) and `dirust-cli` (binary). Tauri becomes another crate depending on `dirust-core`. | The boundary must be designed carefully up front; in return, Tauri plugs in almost for free by calling the library. |
| B) Full hexagonal | Separate domain, application, infrastructure and CLI crates. | Clean on paper, but heavy ceremony and pass-through layers for a tool this size. |
| C) Engine as a background service | A daemon with CLI and Tauri as IPC clients. | Only pays off with folder watching or scheduling (non-goals). Complexity with no benefit today. |

**Chosen: A** (approved by the user). It separates the engine without ceremony, and it's exactly what Tauri expects: a Rust library its backend calls directly.

## 5. Architecture

### 5.1 Workspace layout

```
Cargo.toml                 # [workspace], shared deps, workspace lints
crates/
  dirust-core/             # library: all logic
  dirust-cli/              # `dirust` binary: args, rendering, prompts
  (later) dirust-tauri/    # Tauri backend, depends on dirust-core
templates/                 # built-in templates (embedded into the binary)
locales/                   # en / es message catalogs
docs/
.github/workflows/         # ci.yml, release.yml
```

### 5.2 Engine ↔ interface boundary rules
- `dirust-core` **never** prints, prompts, reads stdin or exits the process. It takes structs and returns typed results that implement `serde::Serialize` (the CLI renders them or emits JSON; Tauri forwards them to the frontend).
- Engine errors use `thiserror` (one enum per module, structured data, no pre-formatted user strings). The CLI maps them to localized messages and stable error codes for `--json`.
- **Progress and cancellation:** long operations take a `&dyn ProgressSink` (minimal trait: `on_event(Event)`) and a cancellation token. The CLI shows progress bars; Tauri will forward events.
- **Traits only where they pay off:** filesystem ops (move, create dir, metadata), trash, clock. They allow testing against temp dirs and fault injection, and isolate OS differences. Everything else is concrete functions and structs.
- **Localization lives in the CLI** (and later in the Tauri frontend). The engine deals in codes and data, except template rendering, which takes a locale for month names and category folder names.

### 5.3 `dirust-core` modules

| Module | Responsibility |
|---|---|
| `scan` | Parallel tree walk (`jwalk`/`ignore`-style crate), filters (hidden, excludes, protected paths), never follows symlinks out of the root. Produces lightweight entries (path, size, times, kind). |
| `classify` | Category by extension, and by content signature when needed (image, video, audio, document, archive, installer, code, other). |
| `metadata` | Effective date (EXIF → created → modified) and any other field a template needs, read lazily only if the template uses it. |
| `template` | Load, validate and render TOML templates (§6). Hand-written placeholder parser, no regex. |
| `plan` | Builds a **pure** `Plan` (no disk writes) tagged with its operation kind (`organize`, `dupes`, `clean`, `undo`): ordered actions (`CreateDir`, `Move`, `RemoveEmptyDir`, `Restore`, `Trash`, `Delete`) with reasons, detected conflicts and a summary. Serializable to JSON. Only `Trash` and `Delete` are destructive. |
| `execute` | Applies a `Plan`: re-validates it (§5.4), checks it is still fresh, takes the apply lock, runs actions one by one with write-ahead journaling (§5.10). |
| `journal` | SQLite journal (`rusqlite`, bundled SQLite): operations, actions, status (`pending`/`done`/`failed`/`skipped`/`unrecoverable`). Backs `history` and `undo`. |
| `dupes` | Staged duplicate detection (§7). |
| `usage` | Size aggregation per folder and category, top-N. |
| `clean` | Per-OS catalog of cleanup targets with estimated size. Produces a `Plan` of `Delete` actions. |
| `config` | User config (TOML) and standard paths (`directories` crate). |
| `platform` | OS-specific bits: trash and restore, cache paths, controlling-terminal access helpers exposed to the CLI, macOS warning. |

### 5.4 Plan → approve → apply
Every disk-changing operation (organize, dupes, clean, undo) follows the same flow:

1. **Compute** a `Plan` (pure, no side effects).
2. **Show or export:** the CLI renders it, or writes it with `--plan-out plan.json`.
3. **Approve:**
   - Only non-destructive actions → auto-approved if `auto_approve = true` or `--yes`; otherwise ask y/N.
   - Any `Trash` or `Delete` action → **always** the PIN confirmation on the controlling terminal. No terminal → exit `3`, nothing applied. This also applies to `dirust apply plan.json`.
4. **Apply** with `execute`, journaling each step.

The plan JSON holds a format version, operation kind, root(s), destination, actions, and for every source its size and mtime, so `apply` can detect a stale plan and fail clearly.

**`apply` never trusts the plan file.** Before touching disk it re-validates every action against the rules of the operation kind that claims to have produced it, and rejects the **whole** plan on any violation:
- `organize`: only `CreateDir`/`Move`/`RemoveEmptyDir`; sources inside the root, targets inside `dest`; nothing touches protected or temp paths.
- `dupes`: only `Trash`, and only for members of a group whose keeper passes the apply-time checks of §7.
- `clean`: only `Delete`, and only inside a currently valid catalog target (§9).
- `undo`: only actions that reverse a journaled operation, matched against the journal.

**Uniform flags:** `organize`, `dupes`, `clean` and `undo` all accept `--dry-run`, `--plan-out F` and `--yes` (the latter only affects non-destructive actions).

### 5.5 Move safety guarantees
- **Name collision at destination:** if content is identical, the source **stays in place** and is reported as a duplicate (suggest `dirust dupes`). If content differs, append ` (1)`, ` (2)`…
- **Never overwrite, enforced atomically:** every rename uses a no-replace primitive (`renameat2(RENAME_NOREPLACE)` on Linux, `renamex_np(RENAME_EXCL)` on macOS, `MoveFileExW` without `MOVEFILE_REPLACE_EXISTING` on Windows). Where unavailable (some filesystems), fall back to hard-link + unlink; if that also fails, skip and report. No check-then-rename. Same rule for cross-device finalization, undo and restore.
- **Cross-device moves** (`EXDEV` on rename): copy to a temporary hidden name in the destination folder, fsync, compare a full BLAKE3 hash of source and copy, preserve mtime and permissions, then no-replace rename into place, and only then remove the source. On any failure, delete the temp copy, keep the original and report.
- **Effective dates are captured at plan time** and journaled, so a cross-device copy (new creation time) does not make a later run move the file again.
- **Protected paths:** refuse to operate on `/`, the home root itself, ancestors of home, system directories, and dirust's own config/data dirs.
- Failure handling per action kind: see §5.9.

### 5.6 `organize` scope
- **Default: top-level files only** (the typical Downloads case). `-R/--recursive` includes subfolders. Never flattens or reshuffles folders without that flag.
- **Idempotent:** a file already at its template target produces no action; running twice moves nothing.
- **Empty folders:** with `--recursive`, folders left empty by the moves are removed via `rmdir` (only if truly empty). Non-destructive `RemoveEmptyDir` action, journaled, recreated by `undo`.
- `organize` never generates `Trash`/`Delete` actions, so an AI can run it end-to-end with `--yes` or `auto_approve`.

### 5.7 Showing what will be approved
Few actions → listed one by one. Many (configurable threshold, ~50) → summary per folder (file count and size), with options in the assistant to show the full list or export it (`--plan-out`). The confirmation always states the exact total of files and bytes affected, and for `Delete` an explicit "this cannot be undone".

### 5.8 Undo
- `undo [id]` reverts the last operation (or a given one) in reverse order.
- Before moving a file back, it checks the file is still where it was left with the size and mtime journaled **after** the move; otherwise reports a conflict and leaves it alone.
- If the original location is now occupied, the no-replace rule applies: conflict reported (exit `4`), both files left untouched, never a silent rename.
- Trashed files are restored (`Restore` action, non-destructive) with the `trash` crate's restore API on Linux (freedesktop) and Windows, with the same occupied-path rule. On macOS they're marked "not restorable".
- `Delete` actions (cache cleanup), and trash items later purged by emptying the trash, are marked `unrecoverable`; undo reports them as such.
- Undo itself produces a `Plan` (kind `undo`) and goes through the normal flow.

### 5.9 Failure policy

| Action | On failure |
|---|---|
| `CreateDir` | Stop the plan (later moves depend on it). |
| `Move` | Skip that file, report, continue. |
| `RemoveEmptyDir` | Skip (folder not empty or not removable), continue. |
| `Restore` | Skip that item, report conflict, continue. |
| `Trash` | Skip that file (or the whole group if keeper checks fail), continue. |
| `Delete` | Skip that file (in use, permissions), continue. |
| Journal write fails | Stop immediately. |

Exit code `4` whenever anything was skipped or conflicted; `1` when the plan stopped; `0` only if every action succeeded. Cancellation (Ctrl+C / token) finishes the current action, then stops cleanly.

### 5.10 Journal integrity
- **Write-ahead:** each action row is written as `pending` (with everything needed to reverse it) **before** touching disk, and marked `done` after.
- On startup, any `pending` rows from a crash are reconciled by checking the filesystem (did the move happen?) and fixed to `done` or `failed`; the user is told.
- If the journal cannot be opened for writing (locked, corrupted, read-only), **abort before the first disk change**. Read-only commands (`usage`, `history`, `template`) still work.
- **One apply at a time:** an exclusive lock file in the data dir is held for the whole apply; a second apply fails with a clear message.
- SQLite in WAL mode with `synchronous = FULL` for the journal.

## 6. Templates

TOML files. Built-ins are embedded in the binary; user templates live in `<config>/dirust/templates/*.toml` (Linux: `~/.config/dirust/templates/`) and win on name clashes.

```toml
name = "photos-trip"
description = "Trip photos and videos: year / event / month"

[vars.event]
prompt = "Trip or event name"
required = true

[[rules]]
match = { category = "image" }
path  = "{year}/{event}/{month:02}-{month_name}"

[[rules]]
match = { category = "video" }
path  = "{year}/{event}/videos"

[fallback]
action = "skip"        # or: path = "other"
```

- **`match`:** by category, extensions, filename glob (via `globset`, not hand-built regex) or size range. First matching rule wins.
- **Placeholders:** `{year}`, `{month}`, `{day}`, `{month_name}`, `{category}` (localized folder name), `{ext}`, `{stem}`, plus template variables (`[vars]`) passed with `--set key=value` or asked by the assistant. Format spec limited to zero-padding (`:02`).
- **Sanitization:** rendered path segments are sanitized (no `..`, no separators injected from variables or metadata, no reserved Windows names, trimmed trailing dots/spaces, length limits).
- **Validation (`template validate`):** syntax, unknown placeholders/variables, unreachable rules, paths escaping the destination. Built so an AI can write a template and check it before use. JSON output lists each issue with a code and location.
- **Built-in templates (MVP):** `by-type` (Documents/Images/Videos/Audio/Archives/Installers/Code/Other), `by-date` (year/month), `photos` (year/month), `photos-trip`, `documents` (type/year), `downloads` (by type, installers and archives apart). Folder and month names follow the configured locale (`en` → `Images`, `03-March`; `es` → `Imágenes`, `03-marzo`).

## 7. Duplicates

**Candidates:** regular files only, checked with `lstat` (symlinks are never followed or counted). Roots are canonicalized and de-duplicated (overlapping roots like `~/Docs ~/Docs/sub` are merged). Files are first grouped by `(device, inode)`: several paths to the same inode are **one** file, reported as hard links, never trashed against each other. Zero-byte files are excluded by default (`--min-size` defaults to 1 byte).

1. Group by **size** (drops almost everything without reading).
2. Groups with 2+ files: **partial hash** (first and last ~16 KiB).
3. Still matching: **full BLAKE3 hash** streamed, parallel with `rayon`. (BLAKE3 is required; non-cryptographic hashes are not acceptable here.)
4. Output: duplicate groups with reclaimable space.
5. **Which to keep:** the assistant lets the user pick per group; strategies for AIs/quick use: `--keep oldest|newest|shortest-path|first-path`. Ordering is deterministic: "first" means order of roots on the command line, then path order; all ties are broken by path. Removals are `Trash` actions → PIN confirmation.
6. **Apply-time checks, per group, right before trashing:** the keeper still exists, is still a regular file with a different inode than the victim, and keeper and victim still have equal BLAKE3 hashes. If any check fails, the whole group is skipped and reported.
7. **Warning** when trash candidates sit inside project or VCS folders (`.git`, `Cargo.toml`, `package.json`… nearby).

Accepts several directories at once (e.g. Downloads and Documents).

## 8. Disk usage
`usage <dir>`: total, top-N largest folders and files, breakdown by category, tree with proportional bars and configurable depth. Full structure with `--json`.

## 9. Quick clean
`clean --list` shows targets available on the current OS with their size; `clean <target...>` builds a plan of **permanent `Delete`** actions → PIN confirmation, not undoable. Initial catalog:
- **Linux:** `~/.cache` (per subfolder), user-owned files in `/tmp` and `$TMPDIR` older than a threshold, thumbnails (`~/.cache/thumbnails`), emptying the user trash.
- **Windows:** `%TEMP%`, `%LOCALAPPDATA%\Temp`, thumbnail cache.
- **macOS:** `~/Library/Caches`, `$TMPDIR`.
- **Common (optional, only if present):** dev tool caches (cargo registry, npm, pip).

**Target validation (at plan time and again at apply time):** every resolved target must be an absolute path that exists, is not protected, and is neither home, an ancestor of home, nor dirust's own dirs. Targets derived from environment variables (`$TMPDIR`, `XDG_CACHE_HOME`, `%TEMP%`…) that are unset, empty, relative or fail these checks are dropped and reported, never guessed.

**Deletion rules:** the plan lists files (summarized in the confirmation per §5.7). At apply time each path is re-checked with no-follow semantics; symlinks are deleted as links, never followed; deletion never crosses into another filesystem; files that appeared after the plan are not touched. Files that can't be deleted (in use, permissions) are skipped and reported (§5.9).

**Emptying the trash:** the confirmation states how many items dirust itself trashed will become impossible to undo, and the journal marks them `unrecoverable`.

## 10. CLI

```
dirust                                  # no args in a terminal → interactive assistant
dirust organize <dir> -t <template> [--dest D] [--set k=v]... [-R|--recursive] [--dry-run] [--plan-out F] [--yes]
dirust apply <plan.json> [--yes]
dirust dupes <dir>... [--keep oldest|newest|shortest-path|first-path] [--min-size N] [--dry-run] [--plan-out F] [--yes]
dirust usage <dir> [--depth N] [--top N]
dirust clean [--list] [target...] [--dry-run] [--plan-out F]
dirust pending                          # list plans waiting for PIN approval
dirust approve [id]                     # review + PIN + apply a pending plan (needs a terminal)
dirust history [--limit N]
dirust undo [id] [--dry-run] [--plan-out F] [--yes]
dirust template list | show <n> | new <n> [--from <n>] | validate <file|n> | path
dirust config get <k> | set <k> <v> | path
```

**Global flags:** `--json`, `--quiet`, `--no-color`, `-v/-vv`, `--no-input` (force non-interactive), `--lang en|es`.

**Humans vs AI:**
- Detects whether stdin/stdout are terminals. If so: prompts, colors, tables, progress bars. If not: **never asks for missing data or y/N**; missing data → clear error. The one exception is the destructive PIN, which follows its own rule (§3: controlling terminal only, `--no-input` disables it, 120 s timeout → exit `3`), so it can never hang a pipeline indefinitely.
- `--json`: exactly one JSON document on stdout (result, or error with a stable `code`); logs go to stderr. JSON keys and codes are **always English**, regardless of locale.
- `--help` includes examples for every subcommand.
- **Exit codes:** `0` success · `1` error · `2` usage error · `3` manual confirmation required · `4` partial success / conflicts.

## 11. Configuration
`<config>/dirust/config.toml`:
```toml
auto_approve = false        # non-destructive actions only
language = "en"             # "en" | "es"; also from --lang or system locale
default_dest = ""           # empty = same as source
exclude = [".git", "node_modules"]
include_hidden = false
list_threshold = 50
```
The journal lives in the data dir (`<data>/dirust/journal.db`).

## 12. Quality process: adversarial auditor

The user requires an **auditor agent** throughout planning and implementation:

- **On specs and plans:** an independent auditor reviews this design and every implementation plan before work starts, looking for gaps, unsafe paths and untestable claims.
- **During implementation:** the auditor writes tests separately from the implementer, with the explicit goal of **breaking the tool**. The implementer does not write the auditor's tests.
- **Attack surface the auditor must cover (minimum):**
  - Filenames: Unicode (NFC vs NFD, emoji, RTL), invalid UTF-8 on Linux, leading dashes, spaces/trailing dots, very long names and paths, case-insensitive collisions, Windows reserved names.
  - Paths: symlinks (loops, pointing outside the root, broken), hard links, `..` and separators injected via template variables or EXIF data, destination inside source, protected paths.
  - Filesystem faults: permission denied, read-only files/dirs, files disappearing or changing between plan and apply (stale plan), disk full, cross-device moves, interruption mid-plan followed by undo.
  - Templates: malformed TOML, unknown placeholders, unbalanced braces, huge or hostile inputs, path traversal, glob edge cases. No regex-based parsing; if a regex is used anywhere, it must be justified and tested against pathological input.
  - Duplicates: same-size different content, partial-hash collisions, empty files, hard links, files changing during hashing.
  - Safety rules: `--yes` never applies `Trash`/`Delete`; no-TTY destructive runs exit `3`; `apply` of a plan with destructive actions still demands the PIN; `--json` output stays valid JSON on every error path.
  - Journal: corrupted or locked DB, concurrent runs, undo conflicts.
- **Tooling:** `proptest` for property tests (e.g. "organize never loses a file", "rendered paths never escape dest", "undo restores the original tree"), `insta` snapshots for JSON output, fault-injection through the filesystem trait, and `cargo-fuzz` targets for the template parser and plan loader (CI runs a short fuzz smoke on Linux).

## 13. Quality gates, CI and releases
- **Lints:** `rustfmt`, `clippy` with `-D warnings` and workspace lints (incl. `clippy::unwrap_used` in non-test code, `redundant_clone`); `cargo-deny` for licenses and advisories.
- **Tests:** unit tests in `dirust-core` with `tempfile`; CLI integration with `assert_cmd`/`assert_fs`; the auditor's adversarial suite (§12).
- **CI (`ci.yml`):** fmt, clippy and tests on Linux, Windows and macOS on every push/PR.
- **Release (`release.yml`):** pushing a `vX.Y.Z` tag builds binaries and attaches them to the GitHub Release with checksums. Proposed: **`dist`** (formerly cargo-dist), which generates the workflow, per-platform archives and shell/PowerShell installers. Targets: Linux x86_64 and aarch64, Windows x86_64, macOS x86_64 and aarch64.
- **Updates:** Dependabot (or Renovate) for crates and GitHub Actions.
- **License:** MIT (already in the repository).
- **Branching:** gitflow. `master` holds releases only (release tags `vX.Y.Z` are cut from it); `develop` is the integration branch; work happens on `feature/<name>` branches off `develop`, merged back via PR. GitHub operations always use the `GeneralErdon` account.

## 14. Expected crates (indicative)
`clap` (derive), `serde`/`serde_json`/`toml`, `rusqlite` (bundled), `trash`, `jwalk` or `ignore`, `rayon`, `blake3`, `kamadak-exif`, `jiff` or `chrono`, `globset`, `directories`, `thiserror`, `anyhow` or `miette` (CLI only), `indicatif`, `dialoguer` or `inquire`, `comfy-table`, `tracing`, an i18n crate (`rust-i18n` or Fluent), `proptest`, `insta`, `assert_cmd`, `assert_fs`. Latest versions and maintenance status are checked at implementation time.

## 15. Left to the builder
- Final pick between equivalent crates (`jwalk` vs `ignore`, `jiff` vs `chrono`, i18n crate, etc.).
- Exact SQLite schema and migrations.
- Visual design of tables, colors and bars.
- Cleanup catalog details beyond what's listed, and age thresholds.
- Implementation order within the MVP.

## 16. Calls made in this design (review these)
These were not explicitly decided by the user; they are design calls open to correction:
1. `organize` takes top-level files only by default; `-R/--recursive` to include subfolders. *(confirmed by user)*
2. `organize` is idempotent and removes folders it leaves empty (only with `--recursive`, undoable).
3. On identical content at the destination, the source stays in place and is reported as a duplicate. `organize` never trashes. *(confirmed by user)*
4. Approval list is summarized per folder above ~50 actions. *(confirmed by user)*
5. The PIN is read from the controlling terminal, and `apply` of a plan with destructive actions still requires it. When none is available (e.g. an AI runs it), the plan becomes a pending approval the user confirms from another terminal with `dirust approve`. *(user's idea; mechanism is a design call)*
6. JSON output keys and error codes are always English, independent of locale.
7. Default language `en`, selectable via config, `--lang`, or system locale.
8. Release tooling: `dist`. (License MIT, user decision.)
9. From the spec audit: `apply` re-validates plans by operation kind; atomic no-replace renames; hashed, temp-file cross-device moves; write-ahead journal with a single apply lock; per-action failure table; dupes ignore symlinks/hard links/empty files and re-check the keeper before trashing; BLAKE3 required; clean targets validated and never followed through symlinks; PIN only on the controlling terminal with a 120 s timeout; undo never overwrites an occupied original path.
