# M2b — folder profile, name captures and assignments (design)

**Parent specs:** `docs/superpowers/specs/2026-12-14-dirust-design.md` (§6, §10) and `docs/superpowers/specs/2026-12-15-m2-organize-design.md` (§2, §6, §8, §11, §15, §16). This document records what M2b adds or changes. Where they disagree, this document wins for M2b.

**Builds on:** M2 (`develop` at `3148e10`): `organize`, the template engine, saved plans, compact JSON, approval flow, `--no-input`.

**Decided with the user on 2026-12-17/18:** the mixed approach (§4.1), a separate assignments file (§4.2), and remembering hand placements (§9). Claude uses only name, type and date, never file contents.

**Reviewed by:** a builder check and an adversarial design audit (2026-12-17). Their findings are folded in below; §15 lists what changed.

## 1. Intent and why

The user wants Claude to tidy **any kind of personal folder**: work, photos, memories, games, activities. Claude should invent a structure that fits the folder, spend few tokens, and never apply anything it did not review. The same features must work for a person who writes templates by hand, without any AI.

M2 can apply a structure, but it cannot *discover* one. M2b adds three things:

1. **`dirust scan`:** a compact profile of a folder, so Claude learns what is in it without a file-by-file listing.
2. **Name captures:** template rules take values from file names, such as `{supplier}`, `{event}`, or a date written in the name. A saved template keeps working later without Claude.
3. **Leftovers and assignments:** files no rule can place are listed compactly. Claude, or a person, assigns them one by one in a separate file. That file goes into the same plan as the rules, with the same approval and undo.

Token cost grows with the number of *leftover* files, not with the size of the folder.

## 2. The agent flow (target experience)

```
1. dirust scan ~/Photos --json                      → profile (bounded size)
2. Claude writes ~/.config/dirust/templates/photos-me.toml
3. dirust template validate photos-me --json        → issues, if any
4. dirust organize ~/Photos -t photos-me --leftovers --dry-run --json --no-input
                                                    → summary + per-rule counts + leftovers
5. Claude writes /tmp/assign.json (outside the source folder) for the leftovers
6. dirust organize ~/Photos -t photos-me --assign /tmp/assign.json --json --no-input
                                                    → exit 3 + plan_file
7. The user approves: dirust apply <plan_file>      → undoable with dirust undo
```

Later, without Claude, `dirust organize ~/Photos -t photos-me` sorts new files with the same rules. Hand-placed files stay where they were put; see §9.

## 3. Goals, non-goals, anti-goals

**Goals**
- A folder profile with a **hard size bound** that does not depend on folder size: at most 16 KiB of JSON, typically under 6 KiB.
- Name captures that an AI or a person can write correctly on the first try, with deterministic, documented matching that runs in linear time.
- Leftovers that can be listed and assigned, merged into one plan with one approval and one undo.
- Every new input validated with stable codes. All problems are reported at once, so an agent can fix them in one round.

**Non-goals**
- Reading file contents: PDF text, image recognition, or audio tags beyond the M2 media dates.
- Renaming files. Captures only build folder paths.
- Regex syntax in templates.
- dirust calling an AI service itself.
- Editing saved plans.
- Re-applying old assignment files: the journal's pins (§9) are the memory, not the file.

**Anti-goals** (failure even if it works)
- A profile or leftover list that grows without bound with the folder.
- An assignment that moves a file nobody named, or that bypasses a safety skip.
- An assignment entry that is silently ignored.
- A name or capture that creates a folder which breaks later runs (hidden, project-like, temp-like or protected).
- A matcher that hangs or explodes on a hostile pattern or name.

## 4. Approaches considered

### 4.1 How Claude invents a structure
| | Approach | Trade-off |
|---|---|---|
| A | Rules only: profile, then template | Cheap and reusable, but files whose meaning is not in name, type or date are never placed. |
| B | Claude assigns every file | Understands meaning, but tokens grow with every file and nothing is reusable. |
| **C** | **Mixed: rules for the bulk, per-file assignment for the leftovers** | **Chosen by the user.** Tokens are spent only on hard files, and the template stays reusable. |

### 4.2 How assignments reach dirust
| | Approach | Trade-off |
|---|---|---|
| a | An `[assign]` table inside the template | One file, but the template fills with names from one folder and stops being reusable. |
| **b** | **A separate file, `organize --assign <file>`** | **Chosen by the user.** Reusable rules stay apart from one-off choices. Same validation, same plan. |
| c | Claude edits the saved plan | Fragile, costs more tokens, and makes it easy to break past validation. |

### 4.3 How name patterns are matched (our call)
| | Approach | Trade-off |
|---|---|---|
| i | Compile to an escaped, anchored `regex` (the roadmap's first idea) | A tested engine, but a new dependency, and regex semantics leak into error cases. The user explicitly wants to avoid regex pitfalls. |
| **ii** | **A small hand-written matcher (dynamic programming, §6.5)** | **Our call.** Linear in pattern × name, no dependency, and exactly the semantics documented here. |

This supersedes M2 spec §11's "compiled regex has a `size_limit`". Instead, the bound comes from the limits in §6.1 and the algorithm in §6.5.

## 5. `dirust scan <DIR>`

Read-only. It creates no plan, takes no journal lock and writes nothing.

```
dirust scan <DIR> [-R|--recursive] [--exclude GLOB]... [--no-examples] [--json]
```

It uses the same scan as `organize`:
- the same hidden-entry rule, excludes and opaque-folder detection;
- the same `root_is_project` and protected-root refusals;
- the same effective date (M2 §7.2, §7.3, §16).

A `scan` and an `organize` of the same folder therefore see the same files. Opaque subfolders are never walked. `--no-examples` leaves out every file name and word value, for users who do not want names sent to an AI.

### 5.1 JSON `data`

Objects are sorted by key; serde_json sorts keys. Wherever order matters, the data is an array.

```json
{
  "source": "/home/u/Photos", "recursive": false,
  "totals": {"files": 4210, "bytes": 51234567890, "subfolders": 12},
  "categories": [{"category": "image", "files": 3900, "bytes": 1}, {"category": "video", "files": 300, "bytes": 1}],
  "extensions": [{"ext": "jpg", "files": 3500}, {"ext": "heic", "files": 400}],
  "extensions_truncated": 0,
  "years": [{"year": "2024", "files": 3000}, {"year": "2020", "files": 800}, {"year": "older", "files": 4}],
  "no_date": 10,
  "date_sources": {"exif": 3800, "video": 290, "created": 100, "modified": 10},
  "name_shapes": [
    {"shape": "IMG_####", "pattern": "IMG_{n0:d4}", "files": 3100,
     "extensions": [{"ext": "jpg", "files": 2900}, {"ext": "heic", "files": 200}],
     "examples": ["IMG_0001.jpg", "IMG_2041.heic", "IMG_9999.jpg"]},
    {"shape": "####-##-## {word}", "pattern": "{n0:d4}-{n1:d2}-{n2:d2} {w0}", "files": 40,
     "extensions": [{"ext": "jpg", "files": 40}],
     "values": [{"position": 0, "distinct": 2, "top": [{"value": "Wedding", "files": 22}, {"value": "Beach", "files": 18}]}],
     "examples": ["2023-05-12 Wedding.jpg"]}
  ],
  "shapes_truncated": {"shapes": 85, "files": 160},
  "non_utf8_names": 0,
  "subfolders": [{"path": "Old phone", "files": 210, "opaque": false}],
  "subfolders_truncated": 0,
  "skipped": {"in_use": 2, "not_a_regular_file": 1, "opaque_dir": 1, "unreadable": 0},
  "budget_truncated": false
}
```

- **`categories`** lists all 8 categories, zeros included, in the fixed `Category::ALL` order.
- **`extensions`:** top 20 by count, ties broken by name. `""` means "no extension".
- **`years`:** at most 30, the most recent first. Older years are summed into `"older"`. Years come from the effective date.
- **`subfolders`:** direct subfolders of the source, at most 50, sorted by file count. Each shows its file count and whether it is opaque.
  - With `-R`, the count includes nested files. Without it, the count is direct files only.
  - Opaque subfolders, and subfolders that cannot be read, report `files: null`.
- **`skipped`** uses the M2 skip reason codes.
- **String cap:** every example, subfolder path, word value and extension is cut to 64 characters, with `…` marking the cut.
- **Byte budget:** the CLI serializes the result. If it is over **16 KiB**, it removes, in this order, the examples and then the values of the last shapes, then the last shapes themselves, until it fits. It then sets `budget_truncated: true`.
- **Caps live in the CLI crate**, as in M2. The core returns full aggregates.

### 5.2 Name shapes

This is what lets Claude write captures without seeing every name. The algorithm works on the **stem**, the name without its last extension, after NFC normalization. Non-UTF-8 names are only counted, in `non_utf8_names`.

1. **Tokenize the stem into runs.**
   - A run of ASCII digits becomes a digit token of that length (`2024` → 4).
   - A run of Unicode alphabetic characters, together with any combining marks inside it, becomes a word token.
   - Every other character (space, `_`, `-`, `.`, `(`, `#`, `{`, non-ASCII digits…) stays literal, one character per token.
2. **Shape key:** the token sequence, with every word token replaced by one word placeholder. Literal characters, `#` and braces included, remain distinct from digit tokens in the key. `IMG_0001` and `DSC_0002` share a key.
3. **Group** files by shape key.
4. **Display (`shape`):**
   - Digit tokens show as `#` repeated.
   - At a word position where every member has the same word (compared by `folder_key`), the word is shown as the first member in sorted order writes it. Other positions show `{word}`.
   - Literal `{`, `}` and `#` are shown doubled (`{{`, `}}`, `##`) so they cannot be confused with placeholders.
   - The display is for reading only.
5. **`pattern`:** a ready-to-use `match.name` (§6) that matches every stem in the group, built from the same tokens:
   - shared words stay literal;
   - other word positions become `{wK}`, unbounded text;
   - digit runs become `{nK:dN}`;
   - other characters stay literal, escaped by the §6.1 rules.

   The agent renames the captures (`{w0}` → `{event}`) before using them.
6. **`values`:** for each `{word}` position (counted from **0** over word tokens), the 5 most common words grouped by `folder_key`, plus `distinct`. Ties are broken by key. Only the first 4 positions are listed.
7. **Sort and cap:** groups are sorted by file count, descending, ties broken by shape key. At most 30 groups are listed. Each shows at most 3 examples (the first in sorted name order) and at most 5 extensions. The rest are counted in `shapes_truncated`.

A stem longer than 128 tokens gets the key `<long>` and joins a single "long names" group with no `pattern`. The work per name is therefore bounded, and the whole profile is linear in the number of files.

### 5.3 Human output

A short report with the same information:
- totals and the category table;
- the top 10 extensions;
- years on one line;
- the top 10 shapes, each with its pattern and one example;
- the subfolders.

It ends with a hint: `Next: write a template (dirust template path) and preview it with dirust organize <dir> -t <name> --dry-run --leftovers`.

### 5.4 Engine boundary

The core gains `profile::profile_folder(root, &ScanOptions, dates) -> io::Result<FolderProfile>`, a `Serialize` type holding full aggregates. It reuses `organize::scan::scan` and the date function. The CLI applies caps, the string cap and the byte budget, and formats the output. The core prints nothing.

## 6. Name captures: `match.name`

`match.name` stops being `unsupported_in_this_version`.

```toml
[[rules]]
match = { name = "Invoice_{supplier}_{year:d4}-{month:d2}", extensions = ["pdf"] }
path  = "Invoices/{supplier}/{year}"

[[rules]]
match = { name = "{year:d4}-{month:d2}-{day:d2} {event}", category = "image" }
path  = "{year}/{event}"
```

### 6.1 Grammar

The pattern is matched against the file's **stem**: the name without its last extension, after NFC normalization. The extension is matched with `extensions`, as in M2. The match is anchored at both ends: the pattern must cover the whole stem.

| Token | Matches |
|---|---|
| literal text | itself, case-insensitively (§6.6) |
| `*` | any run of characters, possibly empty |
| `?` | exactly one character |
| `{name}` | a capture: one or more characters |
| `{name:d}` | a capture: one or more ASCII digits |
| `{name:dN}` | a capture: exactly N ASCII digits, 1 ≤ N ≤ 9 |
| `{name:a}` | a capture: one or more Unicode alphabetic characters or combining marks |
| `{{` / `}}` | a literal brace |

- **Characters.** "Character" means a Unicode scalar value of the NFC stem. Limits are stated in characters.
- **`*` and `?`** are always wildcards. Windows file names cannot contain them. On Unix, where they can appear in names, `?` and `*` also match them.
- **Capture names** are lowercase identifiers (`[a-z][a-z0-9_]*`), like variable names.
- **Non-UTF-8 names** never match a rule with `match.name`. The file falls through to the next rule.
- **Limits:** a pattern is at most 256 characters with at most 16 captures. Runs of consecutive `*` are merged into one.

### 6.2 Which text a capture takes (ambiguity rule)

**Left to right, each capture and each `*` takes the shortest text that still lets the rest of the pattern match the whole stem.**

Example: `{supplier}_{year:d4}*` on the stem `Acme_Corp_2024_03`.
- `supplier` = `Acme` fails, because `Corp` is not 4 digits.
- So `supplier` = `Acme_Corp`, and `year` = `2024`.

This rule is part of the contract. The README documents it with this example.

Splits that this rule cannot make meaningful are **errors** (`ambiguous_split`): an unbounded capture (`{x}`, `{x:d}`, `{x:a}`) directly next to `*` or to another unbounded capture of an overlapping class. Examples:
- `{x}*` would always capture one character.
- `{a}{b}` is ambiguous.

These are fine:
- neighbours that are fixed-length, such as `{year:d4}{month:d2}{day:d2}`;
- neighbours whose classes cannot overlap, such as `{w:a}{n:d}`.

### 6.3 Using captured values

- **Scope.** A capture can be used in the `path` of **the same rule**. A placeholder that is not built-in, not a declared variable, and not a capture of that rule stays `undeclared_variable`.
- **Spelling.** A captured value is taken from the NFC stem, in that spelling. It is sanitized like a variable (M2 §6.5) and then checked by the unsafe-target rules (§8.3).
- **Same folder for case and normalization variants.** `ACME_…` and `Acme_…` go to one folder.
  - That folder uses the spelling of an existing folder at the destination, if there is one.
  - Otherwise it uses the spelling of the first file in sorted path order.
  - The builder check confirmed that the M2 planner already merges planned folders this way. M2b adds tests for it.
- **Date captures.** A capture named `year`, `month` or `day` sets that file's date *for that rule*:
  - `year` must be `{year:d4}`, otherwise `year_not_4_digits`. `month` and `day` must use `d` or `dN`, otherwise `date_capture_not_digits`.
  - If a rule captures `year`, the date placeholders in its path come from the name.
    - A path that uses `{month}` or `{month_name}` with no `month` capture is `date_capture_incomplete`.
    - So is `{day}` with no `day` capture.
    - Capturing `month` or `day` without `year` is also `date_capture_incomplete`, and so is `day` without `month`.
  - **The range of each field is checked inside the matcher, as the capture closes:** year from 1900 to the current year + 1, month 1–12, day 1–31. A value out of range makes the matcher try the next split. For example, `*{year:d4}*` on `IMG_1234_2023` rejects 1234 and captures 2023. Values are parsed without overflow; they are at most 9 digits. Leading zeros are allowed (`{month:d}` on `012` is 12).
  - **Whether the day exists in that month and year (Feb 29, Apr 31) is checked after the match, without backtracking.** If it does not, the rule does not match and the file falls through to the next rule.
  - Files placed this way count under a new `date_sources` key, `"name"`.
- **Already placed.** For a rule whose date comes from the name, the "already placed" shape check compares the date exactly. It is free to compute, unlike M2's metadata dates, which stay wildcards (M2 §13.5). So `2024-05-12 Wedding.jpg` sitting in `2023/Wedding` gets moved.

### 6.4 Validation (new `template validate` codes)

| Code | When |
|---|---|
| `invalid_name_pattern` | unbalanced brace, empty capture name, unknown class, `dN` with N outside 1–9, more than 256 characters or 16 captures. The message names the other syntax when the path padding form (`{month:02}`) is used here, and the reverse in paths. |
| `ambiguous_split` | §6.2 |
| `duplicate_capture` | the same capture name twice in one pattern |
| `capture_shadows_placeholder` | a capture named after a built-in placeholder other than `year`, `month`, `day` (e.g. `{category}`) |
| `capture_shadows_variable` | a capture with the name of a `[vars]` entry |
| `year_not_4_digits`, `date_capture_not_digits`, `date_capture_incomplete` | §6.3 |

`unreachable_rule` stays as in M2. A rule whose only condition is `match.name = "*"` counts as a catch-all.

### 6.5 Matching algorithm and cost

Dynamic programming over states (token index, character position). Each `*` or capture has two transitions: stop here, or take one more character. The "stop" transition is tried first, so the shortest split wins (§6.2). Failed states are memoized.

That is O(tokens × characters) per name and rule: at most 256 × ~765 states, each visited at most once. Range checks for date captures happen when the capture closes, so they are compatible with memoization.

Auditor tests must show that:
- a pattern with 128 `*`/`?` over 10k files with 255-character stems finishes in about a second in release;
- results follow §6.2 exactly.

### 6.6 Case-insensitive comparison

Literal characters are compared one by one, pattern character against stem character. Each is folded with a **1:1 fold**: its `to_lowercase()` if that is exactly one character, otherwise the character itself. That keeps character counts stable for `?` and `dN`, and it needs no dependency. Captured text is always the original NFC text, never the folded text.

## 7. Leftovers: `organize --leftovers`

`--leftovers` adds the files the plan leaves without a place, so they can be assigned:

```json
"leftovers": {
  "total": 37, "truncated": 0, "unassignable": 1,
  "files": [{"path": "IMG_2041.jpg", "reason": "no_rule", "category": "image", "size": 2345678}]
}
```

- **What counts:** only files skipped for `no_rule` and `no_date`. Safety skips are never leftovers.
- **Paths** are relative to the source, built from path components joined with `/`, and sorted.
- **Caps:** at most 500 entries and 64 KiB of paths, both CLI constants. Past either cap, `truncated` counts the rest, and the human output suggests adding rules first.
- **Non-UTF-8 names** cannot be written in an assignment file. They are counted in `unassignable`.
- **Files already hand-placed** (§9) are not leftovers.
- A template with a fallback `path` places everything, so it has no leftovers. `--leftovers` then reports `total: 0`, and the docs say so.
- **Output:** works with `--dry-run`, in the exit-3 flow (`error.details`), and when applying. The human output prints a plain list after the preview.
- **Per-rule counts.** Independently of `--leftovers`, the dry-run summary gains `rules: [{"index": 0, "files": 120}]`, the number of files each rule took. The human output warns about every rule that matched 0 files. That is the signal an agent needs when a pattern is wrong.

## 8. Assignments: `organize --assign <FILE|->`

`-` reads from stdin.

```json
{
  "version": 1,
  "assign": {
    "IMG_2041.jpg": "Memories/Ana's birthday",
    "old/scan 3.pdf": "Work/Contracts"
  }
}
```

### 8.1 Reading and shape

- **Size and encoding.** The input is read through a `take(1 MiB + 1)` reader; a file path also goes through the M2 `open_regular` guard. It must be UTF-8 JSON. A leading BOM is stripped. UTF-16 input (for example, PowerShell 5.1's `>`) gets a message that says so.
- **Top level.** The only allowed keys are `version` (must be `1`) and `assign` (an object). Unknown keys are `syntax` issues, so `"assigns"` is caught.
- **Duplicate keys.** Parsing uses a map visitor that reports a key appearing twice, byte for byte, as `duplicate_key`. No entry is ever silently dropped.
- **Values** are plain literal text: no placeholders, and braces are ordinary characters. They are checked on the raw text before any path join. Each of these is `invalid_target`:
  - `..`, `.` or `~` as a segment, empty segments (`a//b`) and a trailing `/`;
  - an absolute path, a drive prefix (`C:x`), a UNC path or a `\`.

  `""` means the destination root. Segments are then sanitized like rendered segments and checked by §8.3.

### 8.2 Resolving keys

Keys are paths relative to the source, `/`-separated, exactly as `--leftovers` prints them. Matching uses `to_str()` names only, never lossy strings.

| A key… | Result |
|---|---|
| equals a scanned file's path byte for byte | that file |
| equals no path byte for byte, but equals exactly one scanned file's path after NFC on both sides | that file |
| equals several files after NFC (e.g. NFC and NFD `café.jpg` both present on ext4) | `ambiguous_key` issue, listing the candidates |
| equals two keys after NFC | `duplicate_key` |
| names a file that the scan skipped (in use, unreadable, not a regular file) or a path under a skipped folder (opaque, protected, hidden without `--hidden`, excluded, temp) | **not an error**: the file stays where it is. It is reported in `assigned.skipped` with the skip reason, because the disk can change between preview and run |
| names a scanned folder | `not_a_file` |
| names nothing | `not_found`, with a hint to re-run `--leftovers`. Without `-R`, nested keys are `not_found` |
| starts with `./` or `/` | `not_found`, with a hint to write paths as `--leftovers` prints them |

On Unix a `\` in a key is an ordinary character, because it is legal in Linux names. On Windows it is `not_found`.

### 8.3 Unsafe targets (rules and assignments)

Some target folders would break later runs or touch places dirust must never touch. They are rejected whether a rendered rule path or an assignment produces them. A target is unsafe when **one of its segments**:
- starts with `.`, which would create a hidden folder: a downloaded `Invoice_.git_2024.pdf` would otherwise create `Invoices/.git/`;
- starts with the temp prefix `.dirust-tmp-`;
- equals a project marker name (`.git`, `package.json`, `Cargo.toml`, `Makefile`, …: the M2 opaque-folder list);
- ends with a bundle suffix (`.app`, …);
- is, or is inside, an existing opaque folder at the destination;
- is, or is inside, a protected path.

For a **rule**, the file is skipped with the new reason `unsafe_target`. For an **assignment**, it is an `invalid_target` issue (exit 2) that names the key.

This also fixes the M2 deferred minor "files can be moved into an existing folder that is a project". M2's `--set` values keep their M2 behavior, where a leading dot is allowed (M2 ruling), because the user typed them. Captures come from file names, so they are untrusted.

### 8.4 Precedence

- **Assignments come first.** A file named in an assignment gets its assignment before any rule lookup and before the M2 "already placed" shape check.
- **Already placed.** The only such check for an assigned file is whether the target folder equals its current folder, after reusing an existing folder's spelling. If it does, the file counts as already placed.
- **Same handling as rule-placed files** for collision suffixes, duplicate detection, folder creation and path-length checks.
- **Overrides.** An assignment may also override a rule's choice, not only place a leftover.

### 8.5 Errors: `invalid_assignments` (exit 2)

All problems are collected and reported together, and nothing is planned. `error.details.issues` is a list of `{code, key, message}`. The codes are `syntax`, `duplicate_key`, `ambiguous_key`, `not_found`, `not_a_file` and `invalid_target` (§8.1–§8.3).

These checks are strict on purpose. The agent reviewed a specific list, and a typo must not silently leave a file in place.

- An unreadable or oversized input, a FIFO or another non-regular path is `invalid_assignments` with a `syntax` issue. That is consistent with M2's `invalid_plan` for FIFOs.
- A missing file is `io_error`.

### 8.6 Report and approval

The summary JSON gains:

```json
"assigned": {"total": 37, "planned": 33, "already_placed": 2, "overrides": 1,
             "skipped": [{"key": "a.jpg", "reason": "in_use"}]}
```

- **`skipped`** is capped at 10 examples, plus a count.
- **Special folders.** Folders that receive assigned files are marked `special`, so they are always listed (M2 §16 cap rules). Whoever approves sees where every hand-placed file goes.
- **No auto-approve.** A plan with assignments is **never auto-approved** (`auto_approve` is ignored). It needs `--yes`, the y/N prompt, or `apply` of the saved plan.

## 9. Hand placements stay put (later runs)

**Decided with the user (2026-12-18): dirust remembers hand placements.**

Without memory, a later `organize -R` with the same template would move an overridden file back to its rule's folder. It would also list assigned files as leftovers again, so the agent would pay tokens to place them a second time.

### 9.1 Recording

- **Marking moves.** `Action::Move` gains an optional `pinned: bool`. It defaults to `false` and is left out of the JSON when false, so old plans keep their format and `PLAN_FORMAT_VERSION` does not change. The planner sets it on every move that comes from an assignment.
- **Saving pins.** The journal schema goes to version 2 with a new table:

  ```sql
  CREATE TABLE pins (
      path TEXT PRIMARY KEY,                       -- encoded like paths in action_json
      size INTEGER NOT NULL, mtime_ns INTEGER NOT NULL,
      operation_id INTEGER NOT NULL REFERENCES operations(id)
  );
  ```

  The migration from v1 is additive.
- **When a pin is written.** When a pinned move is marked done, the journal writes or replaces the pin for its target, using the stamp recorded after the move (`after_size`, `after_mtime_ns`). This happens in the same transaction as `mark_done`, so it survives a crash exactly like the move record.
- **Saved plans.** The flag travels inside the plan, so `dirust apply <plan_file>` pins too.
- **Undo** of an operation deletes that operation's pins. That happens in the transaction that records the undo, `set_undone_by`.

### 9.2 Using pins

- **Lookup.** `organize` (preview and run) and `scan` open the journal read-only (`open_read_only`). They load the pins whose path is under the source. With no journal, there are no pins.
- **A scanned file whose absolute path has a pin with a matching stamp** (same size and mtime) is skipped with the new reason **`hand_placed`**:
  - it is not moved;
  - it is not a leftover;
  - it is counted in `skipped.by_reason`.
- **A stale pin is ignored.** A pin is stale when the file is gone, or when the file at that path has another size or mtime (it was edited or replaced, or the user moved it away). Stale pins are deleted when an apply next writes to the journal. They never block anything.
- **New assignments win.** A new assignment for a hand-placed file overrides the pin and re-pins the file at its new place.
- **`--include-hand-placed`** treats pinned files as ordinary files for that run. It is for users who change their mind and want the rules to take over. It needs no other change: the run's moves are not pinned, so the old pins go stale once the files move.
- **`scan`** reports `hand_placed: N` in its totals, so the agent knows part of the folder was placed by hand.

### 9.3 Identity

A pin is keyed by the exact absolute path the move produced, in the same encoding the journal already uses for action paths, together with its stamp. dirust created that path, so a later scan finds the file under the same spelling, on every OS. A rename preserves the mtime, and a verified cross-device move records its post-move stamp, so the stamp check holds after either kind of move.

## 10. Engine boundary

- **`template`**
  - `Matcher` gains the name pattern. `Matcher::matches` returns the captures, as `Option<Captures>`: a small vector of `(name, value)`.
  - `RenderCtx` gains the captures and the optional name date.
  - A new module, `template::name_pattern`, holds the parser and the matcher.
- **`organize`**
  - `OrganizeRequest` gains `assignments: Option<Assignments>`.
  - `Assignments::parse(bytes) -> Result<Assignments, Vec<AssignIssue>>` lives in the core.
  - Checks against the scan (§8.2, §8.3) run in the planner and return the same issue type.
  - `PlanReport` gains the leftovers (the full list), per-rule counts, the assignment report and the `unsafe_target` and `hand_placed` skip reasons.
  - The planner receives the pins as data (`Pins`, a path → stamp map) in the request, so it stays testable without a journal.
- **`plan`:** `Action::Move.pinned` (§9.1).
- **`journal`:** schema v2, the `pins` table, pin writes in `mark_done`, pin deletion on undo, `pins_under(root)`, and stale-pin pruning (§9).
- **`profile`:** a new core module (§5.4).
- **CLI**
  - `commands/scan.rs`.
  - The `--leftovers`, `--assign` and `--include-hand-placed` flags.
  - Caps and budgets, the new error codes, `after_help` examples, and `scan` in `COMMAND_NAMES`.

## 11. Documentation

- **README:** a new section, "Letting an AI design a structure". It covers:
  - the §2 flow;
  - the capture grammar;
  - the ambiguity rule, with its example;
  - the assignment file format;
  - "write `assign.json` outside the source folder";
  - the fallback-path note (§7);
  - `--no-examples` for privacy.
- **`--help`:** examples for `scan`, `--leftovers` and `--assign`.
- **Roadmap:**
  - Add a status column: M1 and M2 done, M2b in progress.
  - Update the M2b row: a hand-written matcher instead of regex; leftovers and assignments added.

## 12. New codes

- **CLI error code:** `invalid_assignments` (exit 2).
- **Assignment issue codes:** `syntax`, `duplicate_key`, `ambiguous_key`, `not_found`, `not_a_file`, `invalid_target`.
- **Template issue codes:** §6.4.
- **Skip reasons:** `unsafe_target`, `hand_placed`.
- **Report keys:** `leftovers`, `rules`, `assigned`, `date_sources.name`.

## 13. Review focus for the auditor's test pass

1. **Matcher.** Many `*`, a 128-wildcard pattern, 255-character stems, combining characters, NFD names, and characters whose lowercase is several characters (`İ`). It must stay linear, and results must follow §6.2 exactly.
2. **Captured values as path injection.** `..`, `/`, `\`, reserved Windows names, trailing dots and spaces, very long values, a leading dot, project-marker names, the temp prefix, protected subtrees, and case or normalization variants that must merge into one folder.
3. **Date captures.** 0000 and 1899, the current year + 1 and + 2, 02-29 in leap and non-leap years, a month without a year, backtracking past an out-of-range year, and fall-through to the next rule.
4. **Hostile assignment input.**
   - Keys: exact duplicate JSON keys, NFC/NFD duplicates, NFC and NFD files that coexist, keys with `..`, absolute keys, a key naming a folder, a key under an opaque folder.
   - Input: a FIFO, 1 MiB + 1, BOM, UTF-16.
   - Values: values that escape `--dest`, `~`, `C:x`, a leading dot, a marker name, an assignment onto a protected or opaque path.
   - Races: the file is deleted between preview and run.
5. **Profile bound.**
   - Names: 50k random names, 50k with the same shape, only non-UTF-8 names, a stem of 10k tokens, names full of control characters.
   - Width: 64 subfolders with 255-byte names.
   - The JSON must stay ≤ 16 KiB, and the run must stay linear.
6. **Round trip from `--leftovers` to `--assign`** on every OS. Every printed path must be accepted as a key. That includes spaces, Unicode, a leading dot (with hidden files included), `#`, `{`, and `\` on Unix.
7. **`pattern` field.** For every listed shape, the `pattern` used as `match.name` matches every example of that shape.
8. **Pins:**
   - A crash between the move and `mark_done`.
   - Undo, then a re-run: the file is no longer hand-placed.
   - The file is edited after pinning: the pin goes stale and the file is organized again.
   - The file is moved away and a different file is put at the pinned path: it is not hand-placed.
   - A v1 journal migrates to v2.
   - `--include-hand-placed`.
   - A pinned file that a new assignment re-assigns.

## 14. Left to the builder

- Internal type names and module layout beyond §10.
- The exact human output layout of `scan` and of the leftover list.
- Whether `scan` computes dates in parallel (rayon is available), provided the output is deterministic.
- How a key under a skipped folder is detected (for example, by prefix against the skipped folder paths).
- Defaulting `-t` to `default_template` when `--assign` is used, as M2 does without it.

## 15. Changes from the design reviews (2026-12-17)

1. **Matching scope.** `match.name` matches the **stem**, not the whole name. Otherwise a missing `.*` silently matched nothing, and the profile's shapes are stems anyway.
2. **Ambiguous splits** are errors (`ambiguous_split`) instead of a warning. Per-rule match counts and a "matched 0 files" warning were added (§6.2, §7).
3. **Matcher.** A two-transition DP that is linear per name. The earlier memoized-backtracking claim was quadratic (§6.5).
4. **Case folding.** A 1:1 fold, with captures taken from the NFC text (§6.6).
5. **Date captures.** Per-field ranges are checked inside the matcher, so it backtracks past bad values. The cross-field check comes after, with no backtracking. `year` must be `d4`. The year range is 1900 to the current year + 1. Exact date comparison for already-placed (§6.3).
6. **Profile.** A hard 16 KiB budget, a string cap, `values` limited to the first 4 positions, arrays where order matters, a ready-to-use `pattern` per shape, escaping in the display, NFC before tokenizing, a separate `non_utf8_names` count, `--no-examples`, and 0-based positions (§5).
7. **Assignment keys.** Exact match first, then NFC only when it is unique. `ambiguous_key`. Exact-duplicate detection. `deny_unknown_fields` at the top level. Keys under skipped folders are skips, not errors (§8.1, §8.2).
8. **Unsafe targets** for both rules and assignments (§8.3).
9. **Assignments first.** They are resolved before rules and the shape check (§8.4).
10. **Visibility.** `assigned` report with skips, folders receiving assignments marked `special`, and no auto-approve for plans with assignments (§8.6).
11. **Leftovers.** Byte cap, `no_date` included, fallback note (§7).
12. **Hand placements.** They are remembered in the journal and respected by later runs (§9). This was decided with the user after both reviews raised the issue.

## 16. Amendments from the plan audit (2026-12-18)

The full list of rulings is in `docs/superpowers/plans/2026-12-18-m2b-ai-templates.md` under "Rulings taken while planning". These change what this document says:

1. **Date captures are fixed width.** `{year:d4}`; `{month:d1|d2}`; `{day:d1|d2}`. `{month:d}` is no longer allowed, because a range check at capture close needs a fixed start for the matcher's failure memo to be sound.
2. **A new plan action, `Pin { path, stamp }`.** It pins an assigned file that already sits in its assigned folder, without moving it. It has no inverse; undo removes the operation's pins.
3. **Unsafe-name checks run on the sanitized segment.** They cover every segment built from the file name (`{stem}` and `{ext}` as well as captures), and every assignment segment. They include the `.sln` project rule. Location checks look only at existing levels strictly below `dest`.
4. **A pre-v2 journal opened read-only has no pins.** Stale pins are deleted only on a definite mismatch, and only under the running plan's roots.
5. **Shape patterns use `{wK:a}` for words.** A pattern over the §6.1 limits is omitted. `shape_generic`/`pattern_generic` serve `--no-examples`.
6. **Pins can be lost on HFS+ or after a folder case rename.** That is a safe failure: the file is organized again. §9.3's "on every OS" is softened accordingly.

## 17. Amendments from the adversarial test pass (2026-12-21)

1. **Exact keys win everywhere.** A key that names an entry byte for byte is that entry, also when the scan skipped or never listed it. Only then is NFC tried, over scanned and skipped entries together (§8.2).
2. **Pins are kept per operation** (`PRIMARY KEY (path, operation_id)`), and the newest one counts. Undoing a later placement therefore leaves the earlier one (§9.1).
3. **Pruning keeps the pin of a file that a later, not undone operation moved away.** Undoing that operation brings the file back, still hand-placed (§9.2).
4. **Undo of an operation that only pinned** is a plan with no actions; applying it marks the operation undone and deletes its pins (§16.2).
5. **After a crash**, placements still `pending` count as pins for previews, and `organize` plans again when opening the session changed the pins (§9.1).
6. **Clash suffixes.** A file named `… (n)` (1 to 3 digits) that sits where its name without the suffix belongs is already placed, unless an earlier rule matches the full name. Otherwise the suffix is an ordinary part of the stem (§6.3).
7. **`~`** is an unsafe folder name after sanitizing too, for captures and assignments (§8.3).
8. **`--no-examples`** lists only well-known extensions; the others are counted together as `"*"`, because they may be a piece of a name (§5).
9. **The folder's own path** is cut to 64 characters when it alone breaks the 16 KiB budget (§5.1).
