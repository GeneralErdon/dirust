# dirust

Organize and clean directories (Downloads, Documents, Photos…) safely, from the
command line. Every change is planned first, approved, journaled to SQLite and
can be undone.

> **Status:** early development (milestone 2: organize). Try it with `--dry-run` first.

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
  `package.json`…), anything protected. A source folder that is itself a
  project is refused (`root_is_project`).
- Dates come from EXIF (photos), the container (videos), then birth time,
  then modification time.
- With `-R`, folders emptied by the move are removed (only if empty) and come
  back with `undo`.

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
  `min_size`, `max_size` (`"10MB"`, `"1.5GiB"` or bytes).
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
  `empty_path`, `unreachable_rule` (warning), `unsupported_in_this_version`.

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
