# dirust

Organize and clean directories (Downloads, Documents, Photos…) safely, from the
command line. Every change is planned first, approved, journaled to SQLite and
can be undone.

> **Status:** early development (milestone 3: disk usage). Try it with `--dry-run` first.

- Human-friendly and agent-friendly: `--json` gives exactly one JSON document on
  stdout for every outcome; commands never block without a terminal.
- Never overwrites a file; moves across disks are copied, verified with BLAKE3
  and only then removed from the source.

## Organize

```sh
dirust organize ~/Downloads                  # preview, then asks y/N
dirust organize ~/Downloads --dry-run        # preview only
dirust organize ~/Pictures -t by-date -R     # by year/month, subfolders too
dirust organize ~/Downloads --dest ~/Sorted  # into another existing folder
dirust undo                                  # put everything back
```

- Files are sorted by a **template** (default `by-type`). Running it twice
  does nothing the second time: files already in the folder their rule would
  pick are left alone.
- Never overwrites: a name clash gets ` (1)`, ` (2)`…; a file identical to one
  already there is left in place and reported.
- Left in place, and reported by reason: files modified in the last minute or
  still being downloaded (`.part`, `.crdownload`…), hidden files, symlinks,
  folders that look like a project or an app bundle (`.git`, `Cargo.toml`,
  `package.json`…), anything protected. A source folder that is
  itself a project or bundle, or lies inside one, is refused
  (`root_is_project`). A repository in home itself (dotfiles) does not
  block the folders in it.
- Dates come from EXIF (photos), the container (videos), then birth time,
  then modification time.
- With `-R`, folders emptied by the move are removed (only if empty) and come
  back with `undo`, with the permissions they had (not their dates, tags or
  ACLs).
- Moving to **another disk** is a verified copy, then the original is removed;
  if it changed meanwhile it stays (`source_changed`). Permissions, date and,
  on Linux and macOS, tags and other extended attributes are kept; files that
  lost some because the disk cannot store them are counted (`attributes_lost`).
  Not kept: Windows alternate data streams, macOS ACLs, hard links between
  files (each becomes its own copy) and the holes of sparse files.

## Disk usage

```sh
dirust usage ~/Projects                      # what takes space
dirust usage ~/Projects --depth 4 --top 20   # deeper tree, longer lists
dirust usage ~/Projects --json               # the same for scripts and agents
```

```
/home/ana/Projects: 48.2 GiB on disk, 312405 file(s), 41210 folder(s)

  21.0 GiB   44%  █████████░░░░░░░░░░░  shop/
   9.8 GiB   20%  ████░░░░░░░░░░░░░░░░    node_modules/
   1.1 GiB    2%  ░░░░░░░░░░░░░░░░░░░░    (14 smaller folder(s))
```

Then come categories, the largest folders and the largest files.

- Read-only, and everything counts: hidden files, projects, and folders that
  `exclude` hides from the other commands.
- The output stays short however many files there are: `--top` (default 10)
  limits each list and `--depth` (default 2) the tree. Below the
  first level, folders under 1% are summed as "smaller".
- A folder with 90% or more of its size in one subfolder is left out of the
  largest folders; the subfolder is listed instead. Listed folders can be
  inside one another, so do not add them up.
- Sizes are space on disk (`disk_bytes`); file lengths are `apparent_bytes`. A
  file with several hard links counts once, in the first folder found, so other
  folders holding it show less (on Windows it counts once per name). Space
  shared by copies (btrfs reflinks, APFS clones) and btrfs compression are not
  deducted, so deleting may free less than shown.
- Symlinks are not followed. Unreadable folders, other filesystems and btrfs
  subvolumes are not counted: `not_counted` has how
  many and the first 10 of each, and the exit code stays 0.

## Templates

Built-ins: `by-type`, `by-date`, `photos`, `photos-trip` (needs
`--set event=…`), `documents`, `downloads`. `dirust template list` shows them
and yours; `dirust template show NAME` prints one.

```toml
name = "trips"
description = "Photos by year and trip"

[vars.event]
prompt = "Trip name"
required = true

[[rules]]
match = { category = ["image"], min_size = "100KB" }
path = "{year}/{event}/{month:02}-{month_name}"

[[rules]]
match = { extensions = ["mp4", "mov"] }
path = "{year}/{event}/{category.video}"

[fallback]
action = "skip"            # or: path = "Other"
```

- Match conditions (all optional, combined with AND; the first matching rule
  wins): `category`, `extensions`, `glob` (file name, case-insensitive),
  `min_size`, `max_size` (`"10MB"`, `"1.5GiB"` or bytes), and `name`, which
  can also [capture parts of the file name](#name-captures-matchname).
- Placeholders: `{year}` `{month}` `{day}` `{month_name}` `{category}`
  `{category.KEY}` `{ext}` `{stem}` and your `[vars]`. Zero-padding:
  `{month:02}`. Literal braces: `{{` `}}`. Paths use `/` only.
- Folder names follow `folder_language` (`en`: `Images`, `March`; `es`:
  `Imágenes`, `marzo`) and are made safe on every OS.
- `dirust template new NAME [--from TEMPLATE]` creates one in your template
  folder (`dirust template path`); `-t ./file.toml` uses a file directly.
- `dirust template validate NAME|FILE` reports every issue with a code:
  `syntax`, `unknown_key`, `unknown_placeholder`, `unknown_category`,
  `undeclared_variable`, `unused_variable` (warning), `bad_format_spec`,
  `invalid_glob`, `invalid_size`, `backslash_in_path`, `path_escapes_dest`,
  `empty_path`, `unreachable_rule` (warning), `unsupported_in_this_version`,
  plus the [name capture codes](#name-captures-matchname).

### Name captures: `match.name`

```toml
[[rules]]
match = { name = "Invoice_{supplier}_{year:d4}-{month:d2}", extensions = ["pdf"] }
path  = "Invoices/{supplier}/{year}"
```

The pattern must cover the whole file name **without its extension**, ignoring
case. A capture can be used in the `path` of the same rule.

| Token | Matches |
|---|---|
| text | itself |
| `*` | any run of characters, possibly empty |
| `?` | exactly one character |
| `{name}` | captures one or more characters |
| `{name:d}` | captures one or more digits |
| `{name:d4}` | captures exactly 4 digits (`d1` to `d9`) |
| `{name:a}` | captures one or more letters |
| `{{` `}}` | a literal brace |

- **Which text a capture takes:** from left to right, each capture and each `*`
  takes the shortest text that still lets the rest match. With
  `{supplier}_{year:d4}*`, `Acme_Corp_2024_03` gives `supplier = Acme_Corp` and
  `year = 2024`: `Acme` alone fails, because `Corp` is not 4 digits.
- **Dates from the name:** `{year:d4}`, `{month:d2}` and `{day:d2}` (or `d1`)
  set the file's date for that rule. Values out of range (year 1900 to next
  year, month 1–12, day 1–31) are not matched, and a day that does not exist
  (Feb 30) makes the rule not match.
- Folder names that come from a file name are never hidden, a project marker
  or an app bundle (`.git`, `package.json`, `X.app`…), and nothing is moved
  into a project below the destination: those files stay, as `unsafe_target`.
- A file that got a ` (1)` because of a name clash stays in its folder on later
  runs; the suffix does not become part of the captured text there.
- Limits: 256 characters and 16 captures per pattern.
- `template validate` codes: `invalid_name_pattern`, `ambiguous_split` (such as
  `{a}{b}` or `{a}*`), `duplicate_capture`, `capture_shadows_placeholder`,
  `capture_shadows_variable`, `year_not_4_digits`, `date_capture_not_digits`,
  `date_capture_incomplete`.

## Config

`dirust config get KEY`, `dirust config set KEY VALUE`, `dirust config path`.
The file is TOML; `config set` keeps your comments.

| Key | Default | Meaning |
|---|---|---|
| `default_template` | `by-type` | template when `-t` is not given |
| `folder_language` | `en` | `en` or `es`, for folder and month names |
| `default_dest` | (the source) | destination when `--dest` is not given |
| `exclude` | `.git, node_modules` | entry-name globs never touched (`--exclude` adds more) |
| `include_hidden` | `false` | also organize hidden files |
| `min_age_secs` | `60` | files modified more recently are left as `in_use` |
| `list_threshold` | `50` | above this many actions the preview lists folders, not files |
| `auto_approve` | `false` | skip the y/N question, only in a terminal (see below) |

`auto_approve` never applies under `--json`, `--no-input` or without a
terminal, never to deletions, and can only be turned on by a person at a
terminal.

## Using dirust from an AI agent

dirust never applies a change without `--yes`, and with `--no-input` it never
waits for an answer (without a terminal it never does anyway). So an agent can
plan, show the plan to the user and apply exactly what was reviewed:

```sh
dirust organize ~/Downloads --json --no-input
# exit 3, error.code "confirmation_required", error.details = summary + plan_file
dirust apply <plan_file> --yes --json
# applies that exact plan (re-validated first); exit 0 when done
dirust undo --yes --json   # if the user changes their mind
```

- The summary is compact whatever the folder size (a few KiB): totals,
  destination folders with 3 example names each, skips by reason, renames and
  the date sources. `--detail` adds every action.
- Saved plans live in the data folder and are deleted after 7 days.
- `--dry-run --json` previews without saving anything; `--plan-out FILE`
  writes the full plan for review.

## Letting an AI design a structure

dirust gives an agent a compact profile of a folder instead of a full listing.
The agent writes rules for the bulk and places only the odd files one by one:

```sh
dirust scan ~/Photos --json                  # 1. what is there (at most 16 KiB)
dirust template new photos-me                # 2. prints a path; the agent edits it
dirust template validate photos-me --json
dirust organize ~/Photos -t photos-me --leftovers --dry-run --json --no-input
                                             # 3. files per rule, and what no rule places
dirust organize ~/Photos -t photos-me --assign /tmp/assign.json --json --no-input
                                             # 4. exit 3 with a plan_file to review
dirust apply <plan_file> --yes --json        # 5. applies exactly that plan
```

Every step also works by hand, without `--json` and without any AI.

- **`scan`** is read-only. It reports categories, extensions, years, subfolders
  and **name shapes** (`IMG_####`), each with a `pattern` ready for
  `match.name`. Rename its captures before using it: `{w0:a}` → `{event:a}`.
- **Privacy:** `scan` output contains some file names. `--no-examples` leaves
  out file names and the words in them, and counts unusual extensions together
  as `*`; subfolder names and the folder's own path stay.
- **`rules`** in the summary counts the files each rule took (rules are
  numbered from 0). A rule with 0 files usually means a wrong pattern.
- **`--leftovers`** lists files skipped as `no_rule` or `no_date`, at most 500.
  If `truncated` is not 0, add rules first. A template whose `[fallback]` has a
  `path` places everything, so it has no `no_rule` leftovers.

### Assignment files

```json
{"version": 1, "assign": {"IMG_2041.jpg": "Memories/Ana", "old/scan 3.pdf": "Work/Contracts"}}
```

- Keys are paths as `--leftovers` prints them; values are folders under the
  destination, taken literally (`""` is the destination itself).
- An assignment wins over any rule. Paths in subfolders need `-R`.
- Write the file **outside the folder being organized**, or pass it on stdin
  with `--assign -`. At most 1 MiB of UTF-8 JSON.
- Any mistake is `invalid_assignments` (exit 2) and nothing is planned.
  `error.details.issues` lists all of them: `syntax`, `duplicate_key`,
  `ambiguous_key`, `not_found`, `not_a_file`, `invalid_target`.
- `auto_approve` never approves a plan with assignments.

### Hand-placed files stay put

dirust remembers the files an assignment placed. Later runs leave them alone
(`hand_placed`) while their path, size and modification time are the same;
`--include-hand-placed` organizes them again, and `undo` forgets them. If the
memory is lost (the file was edited, a folder was renamed, or a disk formatted
as HFS+ rewrote an accented name), the file is simply organized by the rules.

## Output contract (`--json`)

Every command prints one envelope on stdout:

```json
{"ok": true,  "command": "apply", "data": { ... }}
{"ok": false, "command": "apply", "error": {"code": "...", "message": "...", "details": { ... }}}
```

- `ok` says whether the command produced its result; **the exit code says how
  it went**. An apply that ran but stopped early is `ok: true` with
  `data.status: "stopped"` and exit 1, so the report (what was done) is not lost.
- Exit codes: `0` success · `1` error or stopped · `2` usage · `3` confirmation
  required · `4` partial or cancelled.
- When a command recovered actions interrupted by an earlier crash, they are
  listed in `data.reconciled` (or `error.details.reconciled`).
- `--help` and `--version` print plain text even with `--json`.

## Build

```sh
cargo build --release
./target/release/dirust --help
```

Requires Rust 1.99 or newer.

## License

MIT
