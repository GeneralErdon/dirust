# M2 — `organize`, templates and config (design)

**Parent spec:** `docs/superpowers/specs/2026-12-14-dirust-design.md` (§5.6, §5.7, §6, §10, §11). This document does not repeat the parent spec; it records what M2 adds or changes and the decisions taken on 2026-12-15. Where they disagree, this document wins for M2.

**Builds on:** M1 (`develop` at `e4db84b`): plan model, re-validation, journaled executor, `apply`/`undo`/`history`, `--json` envelope, exit codes.

**Reviewed by:** a builder check and an adversarial design audit (2026-12-15); their findings are folded in below.

## 1. Intent and why

M1 is a safe engine with nothing that decides *what* to move. M2 makes dirust useful: `dirust organize ~/Downloads` scans a folder, applies a template, shows the plan and — after approval — applies it through the M1 engine, so every change is undoable.

Two users, equally important:
- **A person in a terminal:** one short command, a readable preview, y/N.
- **An AI agent (Claude) driving the CLI:** the user wants to hand folder-tidying to Claude. Claude must spend **as few tokens as possible** — no file-by-file listings unless it asks — and must never apply something it did not review.

dirust must remain fully usable without any AI.

## 2. Scope: M2 and M2b

The user's goal includes Claude *inventing* a structure for a specific folder ("invoices by supplier and year"). That needs a folder profile and templates that take values from file names. To get a usable `organize` sooner, that is split out:

| Milestone | Branch | Delivers |
|---|---|---|
| **M2** (this doc) | `feature/organize` | `organize`, template engine + built-ins, user templates, `template list/show/new/validate/path`, `config get/set/path` incl. `default_template`, compact agent-friendly JSON, en/es folder and month names. |
| **M2b** (own design later) | `feature/ai-templates` | `dirust scan <dir> --json` folder profile; name captures in templates (§11). |

The roadmap gets a new M2b row between M2 and M3.

## 3. Goals, non-goals, anti-goals

**Goals**
1. `dirust organize <dir>` works with no other argument, using `default_template` (shipped default: `by-type`).
2. Six built-in templates (§6.6), embedded in the binary, overridable by name from the user template dir.
3. An agent can write a template file, run `template validate --json`, and fix it from the issue codes without reading docs.
4. Running `organize` twice in a row produces zero actions the second time (idempotent) — also after editing a file, changing time zone or a cross-device move.
5. `--json` output of `organize` stays small regardless of folder size: aggregates plus a few examples; the full action list only on request.

**Non-goals for M2**
- Renaming files. The file name is kept **byte for byte**; the only change ever made is the ` (n)` collision suffix, and every such change is reported.
- Taking values from file names; the `scan` profile (M2b).
- Content sniffing; category comes from the extension only.
- Metadata dates from documents (PDF/Office); only EXIF and video container dates.
- Interactive prompting for missing template variables (M6 assistant).
- Localized CLI messages and `--lang` (M6).

**Anti-goals**
- A file moved somewhere the plan preview did not show, or renamed without being reported.
- A template variable or metadata value making a path escape `dest`, or producing `..`, separators or reserved names.
- A second `organize` run reshuffling files that are already in a correctly shaped folder.
- Breaking a project, repository or app bundle by moving files out of it.
- Moving a file a browser or program is still writing.
- Loading whole files to read EXIF; a scan that is slow on 100k files.
- JSON output that grows linearly with file count by default.
- An agent applying a plan it did not review.

## 4. Approaches considered

| Approach | Trade-off |
|---|---|
| **Split M2 + M2b** ✅ | The user can organize real folders after M2; each PR smaller to plan, audit and review. The template format must leave room for M2b captures (§11). |
| One big M2 including `scan` and captures | One less review round, but a much later first real test and a larger audit surface at once. |

**Name captures (M2b; decided now so M2 leaves room):**

| Approach | Trade-off |
|---|---|
| **Placeholder pattern** `name = "{supplier}_{date}_*.pdf"` ✅ | Readable for people, easy for an AI to write; compiles to an anchored, fully escaped regex on the `regex` crate (linear time, no catastrophic backtracking). |
| Raw regex with named groups | Powerful, but it is the "fragile regex" anti-goal of the parent spec and the user explicitly asked to avoid it. |
| One rule per value (`*Amazon*` → `Invoices/Amazon`) | No new syntax, but doesn't generalize and templates get long. |

**Idempotency under date changes:**

| Approach | Trade-off |
|---|---|
| **Shape matching** ✅ | A file whose current folder matches its rule's path with date placeholders as wildcards is "already placed". Robust to edits, time zones, backups and cross-device copies; no journal lookups; skips metadata reads for placed files (fast second runs). Cost: a file sitting in the *wrong* month folder is not re-sorted. |
| Journal the effective date per move | Only covers files dirust moved and that are unchanged since; adds a plan field that must survive undo comparison and a journal index. Rejected after audit. |

The split, the placeholder pattern and shape matching are my calls after the user said "dale"; the user may correct them.

## 5. Configuration (`<config>/dirust/config.toml`)

Parent §11 keys, with these changes:

```toml
auto_approve = false          # non-destructive actions only; honoured only in an interactive terminal (§7.6)
folder_language = "en"        # "en" | "es": template folder and month names
default_dest = ""             # empty = same as the source; otherwise an absolute path
default_template = "by-type"  # used when `organize` gets no -t
exclude = [".git", "node_modules"]   # globs matched against entry names at any depth
include_hidden = false
list_threshold = 50
min_age_secs = 60             # files modified more recently are skipped as `in_use`
```

- **`folder_language` is separate from the UI language** (parent §11 `language`, which arrives with M6). Changing the language of messages must never rename folders and move every file. `organize --folder-lang en|es` overrides it for one run.
- Missing file → defaults. Unknown key, wrong type or invalid value → error `config_invalid` naming the key and reason; never silently ignored.
- `config get <key>` prints the effective value; `config set <key> <value>` validates first, then writes preserving the user's comments and formatting (`toml_edit`), via temp file + rename **in the directory of the resolved target** (a symlinked `config.toml`, e.g. dotfiles, stays a symlink). `config path` prints the file path. All support `--json`.
- `config set auto_approve true` requires an interactive terminal (stdin and stdout are TTYs, `--no-input` not set); otherwise `confirmation_required`, exit 3. An agent cannot turn it on for itself.
- Precedence: CLI flag > config file > built-in default.
- `auto_approve` covers `organize`, `apply` of organize/undo plans, and `undo` — moves only. Trash/delete (M4/M5) are excluded by type.

## 6. Templates

Format as in parent §6. M2 pins:

### 6.1 Resolution
`-t NAME` looks in `<config>/dirust/templates/NAME.toml` first, then built-ins. `-t ./path/file.toml` (anything containing a path separator or ending in `.toml`) loads that file directly, so an agent can try a template without installing it. Unknown name → `template_not_found` with the available names in `details`.

### 6.2 Match conditions
All optional, ANDed within a rule; a rule with no conditions matches everything. First matching rule wins.
- `category = "image"` or a list.
- `extensions = ["pdf", "docx"]`: case-insensitive, no dot.
- `glob = "IMG_*"`: against the file name only, case-insensitive, via `globset`.
- `min_size` / `max_size`: integer bytes or a string with unit (`"10MB"`, `"1.5GiB"`); decimal and binary units accepted.

`[fallback]` is `action = "skip"` or `path = "…"`; missing → `skip`.

### 6.3 Placeholders
- `{year}`, `{month}`, `{day}`, `{month_name}` — from the effective date.
- `{category}` — the file's category, localized (§6.7).
- `{category.KEY}` — the localized name of a fixed category (`{category.video}` → `Videos`/`Vídeos`), so built-ins never contain hard-coded English folder words.
- `{ext}` — lowercased extension; `{stem}` — the name without its last extension.
- Template variables from `[vars]`.
- The only format spec is zero-padding, `{month:02}`. A literal brace is `{{` / `}}`.
- Template paths use `/` as the only separator; a `\` in a path is a validation error, so trees are identical on every OS.
- The parser is a small hand-written tokenizer over this grammar, not a regex.

### 6.4 Variables
`--set key=value` (repeatable). Required variable with no value → `missing_variable` (exit 2) with the variables and their prompts in `details`. Unknown `--set` key → `unknown_variable` (exit 2). `default` in `[vars.x]` allowed.

### 6.5 Sanitization (folder segments only)
Applies to every rendered **folder** segment, whatever the value came from (variables, `{stem}`, `{ext}`). File names are never sanitized (§3 non-goals).
- A segment never becomes `.`, `..` or empty: empty → `_`, `.` → `_`, `..` → `__`.
- `/`, `\`, NUL, control characters and, on every OS, `<>:"|?*` → `_`.
- Trailing dots and spaces trimmed (then the empty rule applies).
- Windows reserved names (`CON`, `PRN`, `AUX`, `NUL`, `COM1`–`COM9`, `LPT1`–`LPT9`, case-insensitive, also with an extension) get `_` appended to the part before the first dot: `CON` → `CON_`, `con.x` → `con_.x`.
- Each segment truncated to 255 bytes on a char boundary; rendered values normalized to NFC.
- If `{stem}`/`{ext}` is used and the file name is not valid UTF-8, the file is skipped as `invalid_name`.

### 6.6 Built-in templates

| Name | Rules | Fallback |
|---|---|---|
| `by-type` | every file → `{category}` | — (every file has a category) |
| `by-date` | every file → `{year}/{month:02}-{month_name}` | — |
| `photos` | image, video → `{year}/{month:02}-{month_name}` | skip |
| `photos-trip` | var `event` (required); image → `{year}/{event}/{month:02}-{month_name}`; video → `{year}/{event}/{category.video}` | skip |
| `documents` | document → `{ext}/{year}` | skip |
| `downloads` | installer, archive → `{category}` (flat, easy to clean); document, image, video, audio → `{category}/{year}`; everything else → `{category}` | — |

### 6.7 Localized names

| Key | `en` | `es` |
|---|---|---|
| document | Documents | Documentos |
| image | Images | Imágenes |
| video | Videos | Vídeos |
| audio | Audio | Audio |
| archive | Archives | Comprimidos |
| installer | Installers | Instaladores |
| code | Code | Código |
| other | Other | Otros |

Months: `en` `March`, `es` `marzo`; `{month:02}-{month_name}` → `03-March` / `03-marzo`.

**Category table:** embedded extension → category map, case-insensitive, keyed on the last extension (`.tar.gz` → `gz` → archive). No extension → `other`. Installers: `exe msi dmg pkg deb rpm appimage flatpakref apk`.

### 6.8 `template validate <file|name> [--json]`
Reports every issue, not just the first. Each issue: `code`, `severity` (`error`|`warning`), `location` (`rules[2].path`, `vars.event`, plus line/column when the TOML parser provides them), `message`.

Codes: `syntax`, `unknown_key`, `unknown_placeholder`, `unknown_category`, `undeclared_variable`, `unused_variable` (warning), `bad_format_spec`, `invalid_glob`, `invalid_size`, `backslash_in_path`, `path_escapes_dest` (absolute, `..`, drive or UNC prefix), `empty_path`, `unreachable_rule` (warning: any rule after a rule with no conditions; deeper shadowing analysis is out of scope), `unsupported_in_this_version` (§11).

**Envelope and exit:** no errors → `ok: true`, `data: {valid: true, issues: [warnings…]}`, exit 0. Errors → error envelope `template_invalid` with `details.issues`, exit 1 — the same shape `organize` returns for an invalid template, so agents branch on one contract.

### 6.9 Other template commands
- `template list [--json]`: name, description, source (`builtin`|`user`), whether a user file shadows a built-in.
- `template show <name>`: prints the TOML.
- `template new <name> [--from <name>]`: name must match `[A-Za-z0-9_-]{1,64}`; writes a skeleton or copy into the user dir with create-new (never overwrites); prints the path.
- `template path`: prints the user template dir.

## 7. `organize`

```
dirust organize <dir> [-t T] [--dest D] [--set k=v]... [-R] [--exclude GLOB]...
                [--folder-lang en|es] [--dry-run] [--plan-out F] [--detail] [--yes]
```

`<dir>` is required: an agent must never organize the current directory by accident (missing → usage error, exit 2).

### 7.1 Roots
- `<dir>` is resolved once (symlinks followed for the root only, e.g. `~/Downloads` → `/data/...`).
- `--dest` (or `default_dest`) must already exist and be a directory; otherwise `dest_not_found`. No stray folders from a typo.

### 7.2 Scan
- Top-level entries only by default. Top-level **folders** are left untouched and counted under `skipped.by_reason.directory`. `-R` walks subfolders.
- Never follows symlinks. Symlinks, FIFOs, sockets, devices → skipped as `not_a_regular_file`.
- Skipped without being entered or reported per file: hidden entries (dot-names; on Windows also the hidden attribute) unless `include_hidden`; `exclude` globs (config + `--exclude`); `.dirust-tmp-*`.
- **In-progress files:** skipped as `in_use` when the extension is one of `part crdownload download partial opdownload !ut tmp`, when a sibling with the same name plus one of those extensions exists (Firefox's placeholder), or when modified less than `min_age_secs` ago.
- **Opaque folders (with `-R`):** a folder containing any of `.git`, `.hg`, `.svn`, `Cargo.toml`, `package.json`, `pyproject.toml`, `go.mod`, `pom.xml`, `build.gradle`, `*.sln`, `CMakeLists.txt`, `Makefile`, or whose name ends in `.app`, `.bundle`, `.framework`, `.photoslibrary`, `.lrlibrary`, is not entered and nothing inside it moves; counted as `opaque_dir`.
- Unreadable entries → `unreadable`; the scan continues.
- The walk and metadata reads may run in parallel; plan output is deterministic (sources sorted by path bytes).

### 7.3 Effective date
Order: (1) EXIF `DateTimeOriginal` for images / container creation time for video (mp4/mov/heic family); (2) filesystem birth time where available; (3) modification time. Readers read bounded headers only. A date before 1970 or more than one day in the future falls through to the next source; if none is valid the file is skipped as `no_date`. EXIF naive datetimes are local wall time; filesystem times convert to the local time zone. Dates are only computed for files that are not already placed (§7.4).

### 7.4 Already placed (idempotency)
For each file: classify, pick the first matching rule (or fallback), then:
- Compare the file's current parent folder, relative to `dest`, segment by segment against the rule's path pattern. **Date placeholders (`{year}`, `{month}`, `{day}`, `{month_name}`) match any valid value** of their kind (4-digit year, 1–12 with the padding the spec asks for, a month name in `folder_language`); every other segment must equal its rendered value. Segment comparison uses the folder key (NFC + case-fold). A match means **already placed: no action, no metadata read.**
- Otherwise, the target folder is rendered and planned (§7.5).

### 7.5 Planning a move
- **Reuse spellings on disk:** while rendering each folder segment, if a directory entry with the same folder key (NFC + case-fold) already exists at that level, its on-disk spelling is used. This prevents `images` vs `Images` and NFD vs NFC twins, and avoids M1 rejecting a case-only self-move.
- **Target taken by a non-directory:** if any component of the target folder exists as a non-directory (a file called `Images` or `2024`), the affected files are skipped as `target_dir_blocked` — never a plan that stops at apply.
- **Same file:** if the target path exists and is the same file as the source (same dev+inode / file index), no action.
- **Collision with a different file:** among the target name and its existing ` (n)` siblings (`stem (1).ext`, …), any same-size file with identical BLAKE3 content → the source stays, skipped as `duplicate_at_destination`. Otherwise the first free `stem (n).ext` is used and reported in `renamed`. If the suffixed name exceeds the platform name limit → `path_too_long`.
- **Two sources onto one target:** same rules in plan order; an identical earlier source makes the later one `duplicate_in_source`.
- **Name comparison** for collisions is case-insensitive and NFC-normalized on every OS (conservative: on Linux it may add a suffix that wasn't strictly needed, but never fails at apply on macOS/Windows).
- **`CreateDir`:** one per missing level, parents first.
- **`RemoveEmptyDir`** (`-R` only): a source folder that becomes empty through planned moves and holds nothing else — including hidden, excluded, skipped or in-use entries — and is not targeted by any planned move or `CreateDir`. Deepest first; never the root, `dest`, or an ancestor of `dest`.

### 7.6 Approval and apply
- `--dry-run`: plan and show; never apply.
- `--plan-out F`: write the full plan JSON and do not apply; refuses to overwrite (`plan_out_exists`).
- Otherwise approval is needed:
  - `--yes` approves.
  - `auto_approve = true` approves **only when interactive** (stdin and stdout are TTYs and `--no-input` is not set). In a pipe or under `--json` it is ignored, so an agent that only wanted to look never applies anything.
  - Interactive without either: y/N prompt.
  - Non-interactive without `--yes`: exit 3 `confirmation_required`. The plan is saved to `<data>/dirust/plans/<id>.json` and `error.details` carries `plan_file` and the full summary (§8), so the agent reviews and then runs `apply <plan_file> --yes` — exactly what it reviewed. Saved plans older than 7 days are deleted on the next `organize`.
- After approval, apply through the M1 session (journaled, undoable). `apply` re-validates, so a stale plan fails with `stale_plan` rather than doing something new.
- **Recommended agent flow** (in `--help` and README): `organize D --json` → exit 3 with summary and `plan_file` → `apply <plan_file> --yes --json`.

### 7.7 Exit codes
- Plan-time skips (`no_rule`, `duplicate_at_destination`, `in_use`, `opaque_dir`, …) are normal outcomes: `organize` exits 0 on a dry run or a fully applied plan even if files were skipped.
- Exit 4 keeps its M1 meaning: something failed or was skipped **while applying**.
- Exit 3: approval required (§7.6). Exit 2: usage errors incl. `missing_variable`, `unknown_variable`. Exit 1: other errors.

### 7.8 Human output
- At most `list_threshold` actions → listed one by one; above → per-destination-folder summary (files, bytes).
- Always: totals (files, bytes, folders to create, folders to remove), skips by reason, renames.
- The prompt only mentions flags the current command has (fixes M1 deferred minor 7).

## 8. Compact JSON (token budget)

`organize --json` `data` (and `error.details` for exit 3), regardless of folder size:

```json
{
  "template": "by-type", "source": "...", "dest": "...", "recursive": false,
  "folder_language": "en", "dry_run": true, "plan_file": null,
  "totals": {"files": 1830, "bytes": 9123456789, "create_dirs": 7, "moves": 1830, "remove_dirs": 0, "already_placed": 212},
  "folders": [{"path": "Images", "files": 912, "bytes": 1234, "new": true, "examples": ["IMG_0001.jpg", "a.png", "b.webp"]}],
  "folders_truncated": 0,
  "sources": [{"path": "old/project", "files": 40}],
  "date_sources": {"exif": 700, "video": 30, "created": 900, "modified": 200},
  "skipped": {"total": 14, "by_reason": {"no_rule": 9, "duplicate_at_destination": 5},
              "no_rule_extensions": {"weird": 6, "": 3},
              "examples": [{"path": "x.weird", "reason": "no_rule"}]},
  "renamed": {"total": 3, "examples": [{"from": "a/report.pdf", "to": "Documents/report (1).pdf"}]},
  "removed_dirs": {"total": 0, "examples": []},
  "result": null
}
```

- Caps: `examples` ≤ 3 per folder; `folders` ≤ 50 by file count, but folders produced by a fallback path or by sanitization (`_`, `__`, `CON_`…) are always listed; rest counted in `folders_truncated`. `sources` (only with `-R`) ≤ 10; `no_rule_extensions` ≤ 10; skip/rename/removed examples ≤ 10 each. Paths relative to `source`/`dest`.
- `--detail` adds `actions`: the full list in plan format.
- `result` after applying: `done`, `failed`, `skipped`, `operation_id`, `reconciled` (as M1).
- Caps are constants in the CLI crate, not config. All keys and reason codes English and stable.

## 9. Engine boundary

All in `dirust-core`, no printing: config load/save, template parse/validate/render, classification, metadata reads, scan, planner (pure; returns `Plan` + `PlanReport` with skips, renames, date sources and per-folder aggregates), saved-plan store. The CLI parses arguments, renders text/JSON, asks y/N and calls the engine. The JSON summary is built from `PlanReport`, so a future Tauri UI gets the same aggregates.

## 10. New error codes

`config_invalid`, `template_not_found`, `template_invalid` (`details.issues`), `missing_variable`, `unknown_variable`, `plan_out_exists`, `dest_not_found`. Exit 2 for `missing_variable`/`unknown_variable`, 1 for the rest; `confirmation_required` (3) gains `details.plan_file` for organize. M1 codes unchanged. New skip reasons: `directory`, `not_a_regular_file`, `in_use`, `opaque_dir`, `unreadable`, `no_rule`, `no_date`, `invalid_name`, `target_dir_blocked`, `duplicate_at_destination`, `duplicate_in_source`, `path_too_long`.

## 11. Room left for M2b

- `match.name` is reserved for M2b captures: in M2 it is `unsupported_in_this_version`, not `unknown_key`, so M2b is a pure addition.
- Placeholders not built-in and not in `[vars]` stay `undeclared_variable` in M2; in M2b they may be capture names.
- Constraints already fixed for M2b captures: captured values are sanitized like variables; matching is case-insensitive like globs; the compiled regex has a `size_limit`; ambiguity between adjacent captures (`{supplier}_{date}` on `Acme_Corp_2024…`) must be resolved by a documented rule (decided in M2b's design).

## 12. Review focus for the auditor

1. File names in NFD vs NFC, accents, emoji, invalid UTF-8 (Linux), names differing only in case, names at the 255-byte limit plus a ` (n)` suffix.
2. Values that try to escape: `--set event=../../etc`, `/abs`, `C:\x`, `\\server\share`, `CON`, `a/b`, empty, only spaces or dots.
3. `-R` with `dest` inside the source, nested template folders, git repos/SDKs/app bundles, symlink loops, a folder holding only hidden/excluded/in-use entries (must not be removed).
4. In-progress downloads: `.crdownload`, `.part`, Firefox placeholder pairs, files modified seconds ago.
5. Existing `images` vs rendered `Images`, NFD `Imágenes` on disk, a file named `Images` where a folder must go.
6. Idempotency under every built-in template: plan → apply → plan = zero actions, also after touching files, changing `TZ`, and with suffixed collisions.
7. EXIF truncated, huge, lying (year 9999 / 0) or crafted to make the parser read a lot.
8. Placeholder/glob/size parsing: unbalanced braces, `{{`, `{month:3}`, `{month:02x}`, `{category.nope}`, pathological globs, huge or deeply nested TOML.
9. `config set` with bad values, concurrent writes, a config that is a directory or a symlink; `auto_approve` never honoured without a TTY.
10. Approval: no code path applies without `--yes`, interactive y, or interactive `auto_approve`.

## 13. Calls made in this design (review these)

1. M2 split into M2 + M2b.
2. M2b name captures use placeholder patterns compiled to escaped, anchored `regex`.
3. Shipped `default_template` is `by-type`; `organize` with no `<dir>` is a usage error.
4. `-t` accepts a file path.
5. Idempotency by shape matching: a file in a correctly shaped folder is never moved, even if its date folder is "wrong".
6. File names are never changed except the reported ` (n)` suffix; sanitization only applies to folder segments.
7. Collision checks are case-insensitive and NFC-normalized on every OS; existing folder spellings are reused.
8. Windows-forbidden characters sanitized on every OS.
9. `folder_language` is separate from the UI language; default `en`.
10. `auto_approve` is only honoured interactively, cannot be enabled from a non-interactive session, and also covers `undo`.
11. Non-interactive `organize` without `--yes` saves the plan and returns its path (exit 3) so agents apply exactly what they reviewed.
12. Files modified in the last 60 s and known partial-download names are skipped as `in_use`.
13. With `-R`, project folders, repos and app bundles are opaque.
14. `--dest` must already exist.
15. Plan-time skips do not change the exit code.
16. Missing template variables are an error in M2; prompting arrives with the M6 assistant.
17. JSON caps: 3 examples per folder, 50 folders, 10 of everything else; `--detail` for the full list.
18. Spanish uses "Vídeos" (Spain).

## 14. Left to the builder

- Crate picks between equivalents: `jwalk` vs `ignore`, `jiff` vs `chrono`, `nom-exif` vs `kamadak-exif`, `rayon` for parallel metadata reads, `unicode-normalization` + case-folding approach.
- The extension table beyond the installers listed; text layout of the human preview.
- Module layout inside `dirust-core`, following M1's focused-file style.
- How the saved-plan store names files and prunes old ones.

## 15. Amendments from the plan audit (2026-12-16)

- **Project roots.** If the source directory itself contains a §7.2 opaque marker (`Cargo.toml`, `.git`, …), `organize` refuses with `root_is_project` (exit 1). Otherwise a non-`-R` run would move a project's top-level files out of it. Amended 2026-12-22: the same error covers a source that is a bundle or lies inside a project or bundle; the search upwards stops at home, system folders and the temp folder.
- **New error code `already_exists`** (exit 1) for `template new` on an existing name. An invalid template name is `usage_error`. A missing source is M1's `not_found`.
- **Interactive approval.** "Interactive" keeps M1's meaning (stdin and stdout are TTYs, no `--no-input`), so the y/N prompt still appears under `--json` in a terminal. Only `auto_approve` is ignored under `--json`.
- **Dry runs validate.** `--dry-run` and `--plan-out` also run M1 validation, so a preview never shows a plan that applying would reject.
- **Protected paths.** Scans skip protected paths such as `~/Library` and dirust's own dirs, counted as `opaque_dir`.
- **Pruning.** Saved plans older than 7 days are pruned at the start of every `organize`.
- **Brace errors.** Unbalanced braces in a path pattern use the issue code `syntax`.
- **Empty extension.** `{ext}` for a file with no extension renders as `_`.
- **Folder removal.** A folder that is an ancestor of anything the plan creates or moves into is never removed.

## 16. Amendments from the M2 audit and final review (2026-12-16)

- **Effective date.** The media date (EXIF, video) wins when valid. Otherwise the **earlier** valid one of birth time and modification time is used (ties: birth time). Copies, unzips and backup restores keep the mtime but get a new birth time; preferring birth time filed them in the current month for good.
- **Special folders in the summary.** Special folders take the 50 `folders` places first; they no longer bypass the cap, so the JSON never grows with file count (§3). The rest are counted in `folders_truncated`.
- **Already-empty folders.** `-R` removes only folders that its own moves empty; a folder that was empty before is kept.
- **Path length.** A target is skipped as `path_too_long` when it, or a temp name in its folder, would not fit `PATH_MAX` (which counts the trailing NUL).
- **Booleans.** Config booleans accept any case (`true`, `TRUE`).
- **Agents.** The documented agent flow passes `--no-input`, so it never waits even when the harness attaches a terminal.
