# M2b — folder profile, name captures and assignments Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Let an AI agent (or a person) design a structure for any folder:
- `dirust scan` gives a bounded profile of the folder;
- templates take values from file names (`match.name`);
- leftovers are listed and assigned by hand through `--assign`;
- hand placements are remembered, so later runs leave them alone.

**Architecture:**
- All logic lives in `dirust-core`:
  - `template/name_pattern.rs`: the stem matcher;
  - `organize/assign.rs`: the assignment file;
  - `pins.rs`, plus journal schema v2;
  - `profile/`: the folder profile.
- The planner stays free of side effects. Pins reach it as data in `OrganizeRequest`.
- The CLI adds `scan`, the `organize` flags `--leftovers`, `--assign` and `--include-hand-placed`, the caps, the byte budget and the new error code.

**Tech Stack:** no new crates. `unicode-normalization` (already a dependency) provides NFC and `char::is_combining_mark`. No `regex`.

**Spec:** `docs/superpowers/specs/2026-12-17-m2b-ai-templates-design.md`. Its parents are `docs/superpowers/specs/2026-12-15-m2-organize-design.md` and `docs/superpowers/specs/2026-12-14-dirust-design.md`.

## Global Constraints

**Branch and process**
- Branch `feature/ai-templates`; the design is already committed. Open a PR to `develop` at the end, as `GeneralErdon` (`GH_TOKEN=$(gh auth token -u GeneralErdon) gh …`). **Never merge.**
- Every new error code, issue code, skip reason and JSON key is pinned by a core or CLI test.

**Carried over from M1 and M2, unchanged**
- Edition 2024, rust-version 1.99, everything in English.
- `dirust-core` never prints.
- No `unwrap`/`expect` outside tests. Integration tests start with `#![allow(clippy::unwrap_used, clippy::expect_used)]`.
- Borrow over clone. `clippy -D warnings`, `cargo fmt --check` and `cargo deny check` stay clean.
- **No regex:** `grep -rn "regex::" crates/` stays empty.
- Folder key = NFC, then `to_lowercase` (`names::folder_key`).
- Test temp bases are canonicalized with `RealFs.canonicalize` (macOS `/private/var`). Tests that need Linux-only names (non-UTF-8, NFC/NFD coexisting) are `#[cfg(target_os = "linux")]`.

**Values the spec fixes**
- **Name patterns:**
  - at most 256 characters and 16 captures; runs of `*` are merged;
  - classes `d`, `dN` (1 ≤ N ≤ 9), `a`;
  - years from 1900 to the current year + 1.
- **Profile caps (CLI)**, plus a 16 KiB byte budget with `budget_truncated`:

  | Field | Cap |
  |---|---|
  | extensions | 20 |
  | years | 30, plus `"older"` |
  | shapes | 30 |
  | extensions per shape | 5 |
  | subfolders | 50 |
  | each string | 64 characters, cut with `…` |

- **Profile aggregation caps (core, like M2's `FOLDER_EXAMPLES`):** 3 examples per shape, the top 5 values for each of the first 4 word positions, and stems over 128 tokens go to the `<long>` group.
- **Leftovers (CLI):** at most 500 entries and 64 KiB of path text.
- **`assigned.skipped` examples:** 10.
- **Assignment input:** 1 MiB cap and `version = 1`.
- **New codes:**
  - error `invalid_assignments` (exit 2);
  - assignment issues: `syntax`, `duplicate_key`, `ambiguous_key`, `not_found`, `not_a_file`, `invalid_target`;
  - template issues: `invalid_name_pattern`, `ambiguous_split`, `duplicate_capture`, `capture_shadows_placeholder`, `capture_shadows_variable`, `year_not_4_digits`, `date_capture_not_digits`, `date_capture_incomplete`;
  - skip reasons: `unsafe_target`, `hand_placed`, `excluded`;
  - date source: `name`.

**Rulings taken while planning** (each costs little if wrong)
1. **Date captures must be fixed width.** `year` is `d4`; `month` and `day` are `d1` or `d2`. Otherwise `date_capture_not_digits`. This keeps the failure memo of §6.5 sound: a range check at capture close only depends on (token, position) when the capture's start is fixed. The spec's `{month:d}` is dropped.
2. **Shape `pattern` fields** use `{wK:a}` for varying words (spec: `{wK}`). This makes every generated pattern free of `ambiguous_split`. Digit runs longer than 9 become `{nK:d}`. A `*` or `?` inside a Unix name becomes `?` in the pattern.
3. **The new skip reason `excluded`** covers a key that names an existing file the scan never walked (hidden, excluded, temp). It only appears in `assigned.skipped`.
4. **The pin lookup loads every pin** (`Journal::pins()`) and the planner filters by path. The table only holds hand placements, so it stays small.
5. **Unsafe-name checks** run on the **sanitized** segment. They apply to:
   - every segment that contains text from the file name: a capture, `{stem}` or `{ext}`;
   - every assignment segment.

   `unsafe_name(seg)` is true when any of these holds:
   - `seg.starts_with('.')`;
   - it starts with `TEMP_PREFIX`;
   - `project_marker(&[seg])` is some, with the marker compared case-insensitively. That includes the `.sln` suffix rule;
   - `is_bundle(seg)`.

   **Location checks** apply to every target folder:
   - only existing levels **strictly below `dest`** are checked;
   - a level is unsafe if it is opaque, from an `opaque` flag cached in the planner's `Listing` (computed from that level's own listing: marker or bundle name), or if `protected.is_protected(level)` holds;
   - dest itself is never checked, so `dest = ~` keeps working.

   Literal segments and `--set` values keep their M2 behavior.
6. **`overrides`** counts assigned files that some rule would also have matched.
7. **The year bound** is computed from `now` in UTC. A one-day skew at New Year is irrelevant.
8. **`Action::Pin { path, stamp }`** is a new plan action. It records a pin without touching the disk, and it is used for an assigned file that already sits in its assigned folder. Without it, that file would never be pinned, and §9 would fail for it. The action:
   - goes through validate (path within roots, regular file, same stamp);
   - is executed (re-check the stamp, then `mark_done(Some(stamp))`);
   - is reconciled (done if the stamp still matches, otherwise skipped);
   - has **no inverse** for undo, because undo only deletes the operation's pins;
   - is counted in `PlanSummary.pins`.

   It is never destructive.
9. **A v1 journal opened read-only has no pins.** `Journal` remembers its schema version, and `pins()` returns an empty `Pins` below v2. That way `organize --dry-run` and `scan` work before the first write migrates the journal.
10. **Undo never pins.** `inverse()` in `execute/validate.rs` builds moves with `pinned: false`, and `Pin` has no inverse.
11. **Stale pins are deleted only on a definite mismatch**, and only under the roots and dest of the running plan:
    - a regular file with a different stamp;
    - a `NotFound` whose parent directory exists.

    An unmounted drive or a permission error keeps the pin. Pruning runs in every writable session that applies a plan: `organize`, `apply` and `undo`.
12. **`Matcher::matches(...) -> bool` stays as a wrapper.** The new `Matcher::match_captures(...) -> Option<Captures>` does the work, so M2's callers and tests keep compiling.
13. **One round of assignment problems.** `Assignments::parse` returns fatal problems (bad JSON, bad top level, wrong version, encoding) as `Err`. Every other per-entry problem is returned **alongside** the parsed entries. The planner merges them with the key-resolution problems, so the agent sees all of them at once (spec §1).
14. **Profile words.** A word position is "shared" only if every member's word is equal under the matcher's 1:1 fold, with the same character count. That keeps generated patterns matching their members (Greek final sigma, `İ`).
    - A pattern that would exceed 256 characters or 16 captures is `None`.
    - The core also emits `shape_generic` and `pattern_generic`, where every word is `{word}`/`{wK:a}`, for `--no-examples`.
    - `wK` uses the same index as `values.position`.
15. **The byte budget's removal passes, in order:** shape examples (last shape first), shape values, shape extensions, whole shapes, subfolders, extensions. The loop stops when the output fits or nothing is left to remove.
16. **The CLI presents data this way:**
    - leftovers are sorted by their `/`-joined relative string;
    - `years` are strings in JSON (`"2024"`, `"older"`);
    - rule numbers are 0-based everywhere ("rule 0 matched 0 files");
    - files skipped as `no_date` under a fallback path are leftovers too.
17. **`rule_counts`** count rule matches only. Assigned and hand-placed files never reach rule lookup, so they are not counted.
18. **`--assign -` with a terminal stdin** is `usage_error`, so it never blocks.
19. **The no-auto-approve check lives in `confirm::approve`** (`plan.has_pinned_moves()`), so `organize` and `apply` share it.
20. **Pattern literals are NFC-normalized at parse**, and the 256 limit is counted after NFC. `NamePattern` equality compares tokens.
21. **`match.name = "*"` matches non-UTF-8 names too**, so the catch-all warning stays true.
22. **Pin identity can be lost** on HFS+ (NFD read-back) or after the user renames a folder's case. That is a safe failure: the file is simply organized again. It is noted in the README, so the spec's "every OS" claim is softened.

## Review Focus

1. **The full agent flow:**
   1. `scan`, then a template built from a shape's `pattern`;
   2. `--leftovers`, then `--assign`;
   3. `apply`;
   4. a second `organize` plans 0 moves and lists 0 leftovers.

   → Task 8, `agent_flow_round_trip`.
2. **A `-R` re-run after an assignment override.** The overridden file stays where it was assigned. → Task 7, `override_survives_recursive_rerun`.
3. **Captured supplier names that differ only in case** (`ACME_…`, `Acme_…`). They share one folder, whose spelling is the first in sorted order. → Task 3, `case_variants_of_capture_share_folder`.
4. **Assignment files written by Windows PowerShell:**
   - with a BOM, accepted;
   - in UTF-16, the message says UTF-16.

   → Task 4, `bom_is_accepted` and `utf16_is_named`.
5. **Accented names in NFD on disk** (macOS). The capture yields the NFC value, and the folder is created once. → Task 3, `nfd_name_captures_nfc_value`.

---

## File Structure

| File | Responsibility |
|---|---|
| `crates/dirust-core/src/template/name_pattern.rs` (new) | `NamePattern` parser, intrinsic validation, the stem matcher, `Captures`, the 1:1 fold |
| `crates/dirust-core/src/template/{mod,parse,pattern}.rs` | `match.name` in `Matcher`, capture scoping and date validation, `RenderCtx.captures`, exact date shape check, per-segment capture flags |
| `crates/dirust-core/src/organize/{planner,report,mod,date}.rs` | captures and name dates, `DateSource::Name`, rule counts, leftovers, unsafe targets, assignments, pins |
| `crates/dirust-core/src/organize/assign.rs` (new) | `Assignments::parse`, `AssignIssue`, static value checks |
| `crates/dirust-core/src/pins.rs` (new) | `Pins` map type |
| `crates/dirust-core/src/plan.rs` | `Action::Move.pinned`, `Plan::has_pinned_moves` |
| `crates/dirust-core/src/journal/{mod,schema}.rs` | schema v2, pin write in `mark_done`, delete on `set_undone_by`, `pins()`, `prune_stale_pins` |
| `crates/dirust-core/src/profile/{mod,shape}.rs` (new) | `FolderProfile`, shape tokenizer and grouping |
| `crates/dirust-cli/src/commands/scan.rs`, `profile_json.rs` (new) | `dirust scan`, caps, budget, human output |
| `crates/dirust-cli/src/{cli,output,summary}.rs`, `commands/{organize,apply,mod}.rs` | new flags, `invalid_assignments`, `rules`/`assigned`/`leftovers` keys, no auto-approve with pins, pin loading and pruning |
| `README.md`, `docs/superpowers/plans/2026-12-14-dirust-roadmap.md`, `scripts/smoke.sh` | docs, status column, smoke steps |

---

### Task 1: Name pattern parser and matcher

**Files:**
- Create: `crates/dirust-core/src/template/name_pattern.rs`
- Modify: `crates/dirust-core/src/template/mod.rs` (`pub mod name_pattern;`)
- Modify: `docs/superpowers/plans/2026-12-14-dirust-roadmap.md` (status column; see Task 9 for the final text, and add the column now with M1 ✅, M2 ✅, M2b 🚧)
- Test: `crates/dirust-core/tests/name_pattern.rs`

**Interfaces:**
- Produces:
  - `pub struct NamePattern` (Debug, Clone, PartialEq, Eq). Equality is on its tokens.
  - `impl NamePattern`:
    - `pub fn parse(text: &str) -> Result<NamePattern, Vec<PatternIssue>>`. It uses `pattern::PatternIssue` (make `PatternIssue::new` `pub(crate)`).
    - `pub fn capture_names(&self) -> impl Iterator<Item = &str>`, in pattern order.
    - `pub fn date_captures(&self) -> DateCaptures`.
    - `pub fn is_match_all(&self) -> bool`: true only for `*`.
    - `pub fn match_stem(&self, stem: &[char], max_year: i16) -> Option<Captures<'_>>`. The caller passes the stem already NFC-normalized and collected **once per file**. Use `pub fn nfc_chars(s: &str) -> Vec<char>`.
    - The memo is a `Vec<u64>` bitset kept in a `thread_local!` and grown as needed, instead of being allocated per call.
  - `#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)] pub struct DateCaptures { pub year: bool, pub month: bool, pub day: bool }`
  - `#[derive(Debug, Clone, Default, PartialEq, Eq)] pub struct Captures<'p> { pub values: Vec<(&'p str, String)>, pub date: Option<jiff::civil::Date> }`
    - `values` holds every non-date capture as `(borrowed name, NFC text)`, in pattern order.
    - `date` is built from the date captures, with month and day defaulting to 1 when not captured. It is `None` when `year` is not captured.
  - `pub fn fold(c: char) -> char`: the 1:1 fold of spec §6.6.
- **Intrinsic issue codes:**
  - `invalid_name_pattern`, `ambiguous_split`, `duplicate_capture`, `capture_shadows_placeholder`, `year_not_4_digits`, `date_capture_not_digits`;
  - `date_capture_incomplete`: month without year, or day without month.
  - Built-in names (for `capture_shadows_placeholder`): `month_name`, `category`, `ext`, `stem`, and any name starting with `category.`.
- **Algorithm** (spec §6.5):
  - **Expand** the pattern into a token program: `Lit(char)`, `AnyOne`, `Star`, and a capture as `Open(i)`, one mandatory class char, `ClassStar(class)` (only for unbounded captures; `dN` expands to N class chars), then `Close(i)`.
  - **Match** with a recursive `fn go(ti, pos) -> bool` over the NFC stem's `Vec<char>`. `Star` and `ClassStar` try "advance the token" first, then "consume one char and stay". Failed `(ti, pos)` pairs are memoized in a `Vec<bool>` bitmap of size `(T+1)·(N+1)`.
  - **`Close` of a date capture** parses its fixed-width digits and checks the field range (year 1900..=max_year, month 1..=12, day 1..=31). It returns false if out of range, which triggers backtracking.
  - **Recording:** capture start and end positions are written on the success path only.
  - **After the match:** build the `Date` with `jiff::civil::Date::new`. An error (Feb 30) → `None` for the whole match.
  - **Classes:** `d` is `c.is_ascii_digit()`; `a` is `c.is_alphabetic() || unicode_normalization::char::is_combining_mark(c)`. Literals compare `fold(p) == fold(c)`.
- **`ambiguous_split`:** two adjacent tokens that are both unbounded (`*`, `{x}`, `{x:d}`, `{x:a}`). The exception is the pair `{:d}`/`{:a}` in either order, whose classes cannot overlap.

- [ ] **Step 1: Write the failing tests** in `tests/name_pattern.rs`:
  - `literal_match_is_case_insensitive`: `IMG_{n:d4}` on `img_0042` → `values == [("n","0042")]`.
  - `anchored_both_ends`: `IMG_{n:d4}` does not match `IMG_00420` or `XIMG_0042`.
  - `shortest_leftmost_with_backtracking`: `{supplier}_{year:d4}*` on `Acme_Corp_2024_03` → supplier `Acme_Corp`, and the date's year is 2024.
  - `star_is_shortest`: `{a:a}*` on `abc` gives `ambiguous_split` at parse. But `x*{n:d2}` on `xab12` → n = `12`.
  - `question_mark_is_one_char`: `?{n:d1}` on `é5` → n = `5`. `İ` matches `?` as one char.
  - `fold_keeps_char_counts`: `fold('İ') == 'İ'` (its lowercase is 2 chars), and `fold('A') == 'a'`.
  - `date_capture_backtracks_out_of_range`: `*{year:d4}*` on `IMG_1234_2023` → year 2023, with `max_year = 2027`.
  - `invalid_day_does_not_match`: `{year:d4}-{month:d2}-{day:d2}` on `2023-02-29` → `None`; on `2024-02-29` → Some.
  - `year_bounds`: `1899` → None, `1900` → Some, `max_year` → Some, `max_year + 1` → None.
  - `nfd_input_matches_and_captures_nfc`: `{w:a}` on `"Cafe\u{301}"` → value `"Café"`, NFC, 4 chars.
  - `parse_errors`. Each assertion checks that the code is in the issues list:
    - `{` → `invalid_name_pattern`
    - `{a:x}` → `invalid_name_pattern`
    - `{a:d0}` → `invalid_name_pattern`
    - `{a:d10}` → `invalid_name_pattern`
    - 257 chars → `invalid_name_pattern`
    - 17 captures → `invalid_name_pattern`
    - `{a}{b}` → `ambiguous_split`
    - `{a}*` → `ambiguous_split`
    - `*{a:d}` → `ambiguous_split`
    - `{a:a}{b:d}` → ok
    - `{a}_{a}` → `duplicate_capture`
    - `{category}` → `capture_shadows_placeholder`
    - `{year:d2}` → `year_not_4_digits`
    - `{year:d4}{month}` → `date_capture_not_digits`
    - `{month:d2}` → `date_capture_incomplete`
    - `{year:d4}{day:d2}` → `date_capture_incomplete`
    - `{month:02}` → `invalid_name_pattern`, with a message containing `d2`
  - `star_runs_merge`: `a**b` parses equal to `a*b`.
  - `braces_escape`: `{{x}}` matches the stem `{x}`.
  - `hostile_pattern_is_linear`: the pattern `*a*a*a…*a*b` (about 120 tokens) against a **non-matching** stem of 255 `a` chars.
    - Use `#[doc(hidden)] pub fn match_stem_counting(&self, stem, max_year) -> (Option<Captures>, usize)`, which returns the number of state visits.
    - Assert `visits <= 2 * (tokens + 1) * (chars + 1)`.
    - No wall-clock assertion.
  - `nfd_literal_in_pattern_matches_nfc_stem`: the pattern `Cafe\u{301}_{n:d1}` matches the stem `Café_1`.
  - `literal_star_name_is_match_all`: `NamePattern::parse("*").is_match_all()`.
- [ ] **Step 2: Run** `cargo test -p dirust-core --test name_pattern`. Expected: FAIL (module missing).
- [ ] **Step 3: Implement** `name_pattern.rs` per the Interfaces block. Add the roadmap status column.
- [ ] **Step 4: Run** the same command. Expected: PASS.
- [ ] **Step 5: Commit** with message `feat(core): name pattern matcher for template captures`.

---

### Task 2: Templates — `match.name`, captures in paths, exact name dates

**Files:**
- Modify: `crates/dirust-core/src/template/mod.rs`, `parse.rs`, `pattern.rs`
- Test: `crates/dirust-core/tests/template.rs`, `crates/dirust-core/tests/pattern.rs` (new cases)

**Interfaces:**
- Consumes: Task 1.
- Produces:
  - `Matcher` gains a private `name: Option<NamePattern>`.
  - **`Matcher::match_captures(&self, name: &OsStr, stem: Option<&[char]>, category: Category, size: u64, max_year: i16) -> Option<Captures<'_>>`.**
    - It returns `Some(Captures::default())` when every condition holds and there is no name pattern.
    - With a name pattern and `stem == None` (a non-UTF-8 name), the result is `None`, except for `is_match_all()`, which matches.
    - The caller computes `stem` once per file, as `nfc_chars` of `Path::new(name).file_stem()`.
  - `Matcher::matches(&self, name, category, size) -> bool` stays. It calls `match_captures` with `max_year = i16::MAX`.
  - `Matcher::is_catch_all` is also true when the only condition is `name = "*"`.
  - `Rule` gains `pub fn captures_date(&self) -> bool`: the rule's name pattern captures `year`.
  - `RenderCtx` gains `pub captures: &'a [(&'a str, String)]`. `Part::Var(name)` looks in `captures` first, then in `vars`. Every existing struct literal passes `&[]`:
    - planner;
    - `tests/pattern.rs:11`;
    - `tests/audit_m2_templates.rs:503`.
  - `PathPattern::matches_shape`:
    - when `ctx.date` is `Some`, the date parts compare exactly against the rendered values;
    - when it is `None`, they stay wildcards, as in M2.

    Update the doc comment.
  - `PathPattern::render_checked` now returns `Result<Rendered, RenderError>`, with `pub struct Rendered { pub segments: Vec<String>, pub changed: bool, pub captured: Vec<bool> }`. `captured[i]` is true when segment `i` contains a `Var` filled from `captures`, or a `{stem}` or `{ext}`: text taken from the file name (ruling 5).
  - Validation in `parse.rs`:
    - `match.name` is parsed with `NamePattern::parse`; its issues are reported at `rules[i].match.name`.
    - `capture_shadows_variable`: a capture named like a `[vars]` entry.
    - `date_capture_incomplete`: a rule that captures `year` but whose path uses `{month}`/`{month_name}` without a `month` capture, or `{day}` without a `day` capture.
    - `check_variables` accepts a rule's own capture names in that rule's path. Using one in another rule, or in `fallback.path`, stays `undeclared_variable`.
    - A path placeholder with a name-class spec (`{n:d4}`) is `syntax`, with a message that names the path form `:02`. This is the spec §6.4 "reverse" message.
  - **Existing tests to update**, so they assert the new behavior:
    - `tests/template.rs:154-179` asserted `unsupported_in_this_version` for `match.name`. Now `match.name` is valid, and a bad pattern gives `invalid_name_pattern`.

- [ ] **Step 1: Failing tests.**
  - In `tests/template.rs`:
    - `name_match_is_supported`: the template from spec §6 validates with no issues.
    - `capture_used_in_other_rule_is_undeclared`.
    - `capture_shadows_variable_is_reported`.
    - `path_month_without_month_capture_is_incomplete`.
    - `match_star_is_catch_all`: a later rule gets `unreachable_rule`.
    - `name_pattern_issue_location`: the issue has `location == "rules[0].match.name"`.
    - `matcher_returns_captures`: `match_captures` on `Invoice_Acme_2024-03.pdf` (with `max_year` 2027) returns `[("supplier","Acme")]` and the date 2024-03-01.
    - `path_with_name_class_names_padding_syntax`.
    - `non_utf8_never_matches_name_rule` (linux).
  - In `tests/pattern.rs`:
    - `captures_render_and_flag_segments`: `Invoices/{supplier}/{year}` with captures → segments `["Invoices","Acme","2024"]`, `captured == [false,true,false]`.
    - `shape_compares_date_exactly_when_given`: `{year}/{event}` with date 2024 does not match `["2023","Wedding"]`, and does match `["2024","wedding"]`.
    - `shape_wildcards_without_date`: the M2 behavior is unchanged.
- [ ] **Step 2: Run** `cargo test -p dirust-core --test template --test pattern`. Expected: FAIL.
- [ ] **Step 3: Implement** per the Interfaces block. Update every `matches` and `render_checked` caller: the planner passes `max_year`, computed from `now` (Task 3 uses it), and it compiles against `Rendered`.
- [ ] **Step 4: Run** `cargo test -p dirust-core`. Expected: PASS. The M2 suites still pass.
- [ ] **Step 5: Commit** with message `feat(core): match.name captures in template rules`.

---

### Task 3: Planner — captures, name dates, rule counts, leftovers, unsafe targets

**Files:**
- Modify: `crates/dirust-core/src/organize/planner.rs`, `report.rs`, `date.rs`, `scan.rs` (make `MARKERS`, `BUNDLE_SUFFIXES` and `is_bundle` `pub(crate)`)
- Test: `crates/dirust-core/tests/planner.rs` (new cases)

**Interfaces:**
- Consumes: Task 2.
- Produces:
  - `DateSource::Name` (serialized as `name`).
  - `SkipReason::UnsafeTarget` (`unsafe_target`), `SkipReason::HandPlaced` (`hand_placed`; used in Task 5) and `SkipReason::Excluded` (`excluded`; Task 4).
  - `PlanReport` gains:
    - `pub rule_counts: Vec<usize>`: one entry per rule, the files the rule matched (planned, placed or skipped afterwards);
    - `pub leftovers: Vec<Leftover>`: `no_rule` and `no_date` files, sorted by path;
    - `pub assigned: Option<AssignReport>` (Task 4).
  - `#[derive(Serialize, Debug, Clone, PartialEq, Eq)] pub struct Leftover { #[serde(with pathcodec)] pub path: PathBuf, pub reason: SkipReason, pub category: Category, pub size: u64 }`. `path` is absolute; the CLI makes it relative.
  - `pub(crate) fn unsafe_name(segment: &str) -> bool` in `organize/scan.rs`, next to the marker lists, as defined in ruling 5. Make `project_marker` and `list_names` `pub(crate)`.
  - `Listing` gains `opaque: bool`, set when it is built from the same `read_dir`.
- Behavior:
  - **Rule lookup.** `classify` finds the first rule with `matches(...)` returning `Some(caps)`. The `Job` keeps `rule_index`, `captures` and `name_date: Option<Date>` (from `caps.date` when the rule `captures_date()`).
  - **Already placed.** For a name-date rule, the shape check uses `ctx.date = name_date` and the captures.
  - **Date lookup.** In `plan()`, a job with `name_date` gets `Some((d, DateSource::Name))` without calling `dates`.
  - **Unsafe targets.** After rendering:
    - any `captured[i]` segment whose sanitized text is `unsafe_name` is an `unsafe_target` skip;
    - in `resolve_folder`, an existing level strictly below `dest` that is opaque (cached `Listing.opaque`, or `is_bundle(name)`) or `protected.is_protected(level)` is an `unsafe_target` skip.
  - **Per-file work.** Each file's `nfc_chars(stem)` is computed once and reused for every rule.
  - **Leftovers.** `no_rule` and `no_date` skips also push a `Leftover`. `Fallback::Path` files are never leftovers.

- [ ] **Step 1: Failing tests** (fixed `dates` returning `(2024-03-05, Modified)`, a template written to a temp file through `parse_template`):
  - `capture_builds_folder`: `Invoice_Acme_2024-03.pdf` with the §6 invoice rule → `Move` to `Invoices/Acme/2024/…`, and `date_sources == {name: 1}`. The `dates` closure is never called (counter).
  - `case_variants_of_capture_share_folder`: `Invoice_ACME_2024-01.pdf` and `Invoice_Acme_2024-02.pdf` → one `CreateDir(Invoices/ACME)`, and both moves go there (`ACME` sorts first).
  - `nfd_name_captures_nfc_value`: `"2023-05-12 Cafe\u{301}.jpg"` with `{year}/{event}` → target folder `2023/Café`, NFC bytes.
  - `name_date_already_placed_is_exact`: `2024-05-12 Wedding.jpg` inside `2023/Wedding/` with `-R` → moved to `2024/Wedding/`. Inside `2024/Wedding/` → `already_placed`.
  - `invalid_name_date_falls_through`: `2023-02-30 x.jpg` with rules `[name-date rule, by-type catch-all]` → placed by rule 1, and `rule_counts == [0, 1]`.
  - `captured_dot_segment_is_unsafe`: `Invoice_.git_2024-01.pdf` → `unsafe_target`, and no `CreateDir`.
  - `captured_marker_name_is_unsafe`: suppliers `Makefile`, `Makefile.`, `Makefile ` (trimmed by sanitizing), `a.sln` and `X.app.` → all `unsafe_target`.
  - `stem_segment_is_checked`: `Docs/{stem}` with `package.json.bak` → `unsafe_target`.
  - `dest_equal_home_is_not_unsafe`: protected paths built from a fake home equal to dest → `by-type` plans normally.
  - `existing_project_at_dest_is_unsafe`: `Images/` exists and contains `.git/`; `a.jpg` with `by-type` → `unsafe_target`. This closes M2's deferred minor.
  - `set_value_with_leading_dot_still_allowed`: a `{event}` var with `--set event=.hidden` plans `.hidden/` (M2 ruling kept).
  - `leftovers_list_no_rule_and_no_date`: `photos` on `a.txt`, plus a by-date template with `dates → None` → both appear in `leftovers` with category and size, sorted.
- [ ] **Step 2: Run** `cargo test -p dirust-core --test planner`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `cargo test -p dirust-core`. Expected: PASS.
- [ ] **Step 5: Commit** with message `feat(core): planner uses captures, name dates and refuses unsafe targets`.

---

### Task 4: Assignments — file format and planner integration

**Files:**
- Create: `crates/dirust-core/src/organize/assign.rs`
- Modify: `organize/mod.rs` (`pub mod assign;`, `OrganizeRequest.assignments`, `OrganizeError::InvalidAssignments`), `planner.rs`, `report.rs`, `plan.rs`
- Test: `crates/dirust-core/tests/assign.rs`, `crates/dirust-core/tests/planner_assign.rs`

**Interfaces:**
- Consumes: Task 3.
- Produces, in `assign.rs`:
  - `#[derive(Serialize, Debug, Clone, PartialEq, Eq)] pub struct AssignIssue { pub code: &'static str, pub key: Option<String>, pub message: String }`
  - `#[derive(Debug, Clone, Default, PartialEq, Eq)] pub struct Assignments { entries: Vec<Assignment> }`, with `pub fn iter(&self) -> impl Iterator<Item = &Assignment>` and `pub fn len(&self) -> usize`.
  - `#[derive(Debug, Clone, PartialEq, Eq)] pub struct Assignment { pub key: String, pub segments: Vec<String> }`. The segments are already sanitized and checked; empty means the destination root.
  - `OrganizeRequest.assignment_issues: Vec<AssignIssue>`: the non-fatal parse issues, which the planner merges.
  - `pub fn parse(bytes: &[u8]) -> Result<(Assignments, Vec<AssignIssue>), Vec<AssignIssue>>` (`Assignments::parse`). `Err` is for fatal problems only; per-entry issues come in the `Ok` tuple, and those entries are left out of `Assignments` (ruling 13):
    - It strips a UTF-8 BOM. If the input starts with `FF FE`/`FE FF`, or every other byte is `00` in the first 64 bytes, it reports one `syntax` issue whose message contains `UTF-16`.
    - The top level is a `#[serde(deny_unknown_fields)]` struct `{ version: u32, assign: EntryList }`. `EntryList` has a hand-written `Deserialize` with a `MapAccess` visitor that collects `Vec<(String, String)>` in order.
    - Every serde error becomes one `syntax` issue with serde's message. `version != 1` is `syntax`.
    - Then the checks, all collected:
      - `duplicate_key`: the same bytes twice, or equal after NFC;
      - value checks (spec §8.1): `invalid_target`;
      - `unsafe_name` on every value segment, **after** `sanitize_segment`: `invalid_target`.
  - `pub const MAX_ASSIGN_BYTES: usize = 1 << 20;`, used by the CLI reader.
- Produces, in `organize/mod.rs`:
  - `OrganizeRequest.assignments: Option<Assignments>` (existing callers pass `None`).
  - `OrganizeError::InvalidAssignments(Vec<AssignIssue>)`, with the message `"the assignments file has {n} problem(s)"`.
- Produces, in `plan.rs`:
  - `Action::Move` gains `#[serde(default, skip_serializing_if = "std::ops::Not::not")] pinned: bool`. Update every constructor.
  - `pub fn has_pinned_moves(&self) -> bool` on `Plan`: true when there is any pinned `Move` or any `Pin`.
  - `inverse()` in `execute/validate.rs` sets `pinned: false`. Every other `Action::Move { from, to, stamp }` pattern gets `..` (`execute/mod.rs:310`, `journal/reconcile.rs:80`).
- Produces, in `report.rs`:
  - `#[derive(Serialize, Debug, Clone, Default, PartialEq, Eq)] pub struct AssignReport { pub total: usize, pub planned: usize, pub already_placed: usize, pub overrides: usize, pub skipped: Vec<AssignSkip> }`
  - `AssignSkip { pub key: String, pub reason: SkipReason }`
- **Key resolution** (spec §8.2), in the planner before classifying:
  - **Before any filesystem access:**
    - a key that is empty, or has an empty, `.` or `..` component, is `not_found`;
    - so is a key that starts with `/` or `./`, or that has a drive or UNC prefix, with the message hint "write paths as `--leftovers` prints them";
    - on Windows, a key containing `\` is `not_found`.
  - Build `exact: HashMap<String, usize>` from each scanned file's relative path. The path is made from components joined with `/`, and only `to_str()` names are used. Also build `nfc: HashMap<String, Vec<usize>>`.
  - **Resolution order:**
    1. Without `-R`, a key containing `/` is `not_found`.
    2. An exact match wins.
    3. Otherwise a unique NFC match wins. More than one NFC match is `ambiguous_key`, with the candidates in the message.
    4. Otherwise, if the key **equals** a skipped **directory** entry (`directory` or `opaque_dir`), it is `not_a_file`.
    5. If it equals a skipped file, or lies under a skipped folder, it goes into `AssignReport.skipped` with that reason. "Under a skipped folder" means a prefix match on the skipped folder's relative path followed by `/`.
    6. Otherwise, walk the key from `source` one component at a time:
       - each intermediate level must be a real directory (`fs.entry` is `Dir`, not a symlink) **and** contain that exact component name in its `read_dir` listing;
       - then the last component must be in its parent's listing with that exact name.

       A failure at any point is `not_found`. That catches wrong-case keys on case-insensitive filesystems.
    7. Finally, `fs.entry` on the last component:
       - `File`: an `excluded` skip;
       - `Dir`: `not_a_file`;
       - `Symlink` or `Other`: a `not_a_regular_file` skip.
- **Placement:**
  - `classify` checks the assignment index first. An assigned file becomes `Job` target `Assigned(&[String])`: no rule lookup, no shape check, no date. `overrides += 1` if some rule matches.
  - The segments go through `resolve_folder`. Location checks failing there (opaque or protected level), or a `target_dir_blocked`, become an `invalid_target` issue for that key. An `unreadable` level becomes an `assigned.skipped` entry.
  - **Already in place.** An assigned file already in its assigned folder emits `Action::Pin { path, stamp }` (ruling 8) and counts in `already_placed`.
  - **Every assigned key that is not an issue is accounted for:** `total == planned + already_placed + skipped.len()`. That includes `duplicate_at_destination`, `duplicate_in_source`, `path_too_long` and `unreadable` coming out of `choose_target`.
  - Folders that receive assigned files are `special`.
  - Moves are emitted with `pinned: true`.
  - All issues are collected. If there are any, the result is `Err(InvalidAssignments(issues))`.

- [ ] **Step 1: Failing tests.**
  - In `tests/assign.rs`, parse cases:
    - `valid_file_parses_in_order`.
    - `exact_duplicate_key_is_reported`: raw JSON with `"a.jpg"` twice → `duplicate_key`.
    - `nfc_duplicate_key_is_reported`.
    - `unknown_top_level_key_is_syntax` (`"assigns"`).
    - `missing_assign_is_syntax`.
    - `version_2_is_syntax`.
    - `bom_is_accepted`.
    - `utf16_is_named`: UTF-16LE bytes with BOM → a message containing `UTF-16`.
    - `bad_values_are_invalid_target`: each of `..`, `a/../b`, `.`, `~/x`, `/abs`, `C:x`, `\\\\srv\\x`, `a\\b`, `a//b`, `a/`, `.hidden`, `Makefile`, `X.app`, `.dirust-tmp-1` gives an `invalid_target` with its key.
    - `all_issues_reported_together`: three bad entries → three issues.
    - `empty_value_is_root`: `""` → `segments == []`.
  - In `tests/planner_assign.rs`:
    - `assignment_places_leftover`: `IMG_2041.jpg` with `photos-trip` vars set, plus an assignment to `Memories/Ana` → `Move` with `pinned: true`; the folder is special; `assigned.planned == 1`.
    - `assignment_overrides_rule_and_shape`: with `-R`, `2024/IMG_5.jpg` under `by-date`, assigned to `Memories/X` → moved; `overrides == 1`.
    - `assignment_to_current_folder_is_placed`: it emits one `Pin` and counts in `already_placed`.
    - `assigned_accounting_holds`: a mix of planned, placed, duplicate and in-use keys → `total == planned + already_placed + skipped.len()`.
    - `dotdot_key_is_not_found_without_disk_access`: `../outside.txt`, where the file exists outside the source → `not_found`.
    - `wrong_case_key_is_not_found`: on every OS, the key `img.JPG` for the file `IMG.jpg` → `not_found`.
    - `key_naming_top_folder_is_not_a_file`: without `-R`, the key `Photos` for a top-level folder.
    - `missing_key_is_not_found`, `nested_key_without_recursive_is_not_found`, `folder_key_is_not_a_file`.
    - `in_use_assigned_file_is_reported_skipped`: mtime now → `assigned.skipped == [{key, in_use}]`, and the run is not an error.
    - `key_under_opaque_folder_is_skipped` (with `-R`).
    - `hidden_file_key_is_excluded`.
    - `assignment_into_existing_project_is_invalid_target`.
    - `ambiguous_nfc_files` (linux): the files `\u{1EAD}.jpg` (NFC) and `a\u{323}\u{302}.jpg` (NFD) both exist. The key `a\u{302}\u{323}.jpg` matches neither exactly, and both after NFC → `ambiguous_key`. The exact NFD key → that file only.
    - `plan_with_pins_round_trips_json`: serde JSON of the plan contains `"pinned":true` only on assigned moves; M1 `validate` passes.
- [ ] **Step 2: Run** `cargo test -p dirust-core --test assign --test planner_assign`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `cargo test -p dirust-core`. Expected: PASS. M1 plan JSON tests still pass, because `pinned` is omitted when false.
- [ ] **Step 5: Commit** with message `feat(core): assignment files merged into organize plans`.

---

### Task 5: Pins — journal v2 and hand-placed skips

**Files:**
- Create: `crates/dirust-core/src/pins.rs`
- Modify: `journal/schema.rs`, `journal/mod.rs`, `organize/mod.rs`, `planner.rs`, `lib.rs`
- Test: `crates/dirust-core/tests/journal_pins.rs`, `crates/dirust-core/tests/planner.rs` (new cases)

**Interfaces:**
- Consumes: Task 4 (`pinned`).
- Produces:
  - `#[derive(Debug, Clone, Default, PartialEq, Eq)] pub struct Pins(HashMap<PathBuf, FileStamp>)`, with:
    - `pub fn insert(&mut self, path: PathBuf, stamp: FileStamp)`;
    - `pub fn is_hand_placed(&self, path: &Path, stamp: FileStamp) -> bool`;
    - `pub fn len(&self) -> usize`;
    - `pub fn iter(&self) -> impl Iterator<Item = (&Path, FileStamp)>`.
  - **`Action::Pin { path: PathBuf, stamp: FileStamp }`** (ruling 8):
    - serde `pin`;
    - `PlanSummary.pins: usize`;
    - validate: within roots, `fs.entry` is `(File, stamp)`, else the usual `changed` error;
    - executor: re-check the stamp, then `mark_done(id, Some(stamp))`;
    - reconcile: a pending `Pin` is `done` if the stamp matches, otherwise `skipped`;
    - undo plan builder: `Pin` has no inverse;
    - `is_destructive` is false;
    - `journal::action_key`: `Pin(path)`.
  - Journal `SCHEMA_VERSION = 2`. The `V2` migration runs `CREATE TABLE pins (...)` as in spec §9.1, keyed by `path TEXT PRIMARY KEY`, the JSON of `EncodedPath`. `migrate` applies V1 when the version is below 1 and V2 when it is below 2.
  - **`mark_done`** runs inside one transaction:
    - it updates the action;
    - it reads its `action_json`;
    - if that is a `Move` with `pinned == true` (target `to`) or a `Pin` (its `path`), and `after` is `Some`, it runs `INSERT OR REPLACE` into `pins` with `operation_id`.

    `resolve_pending(Done)` gets this for free.
  - **`set_undone_by`** also runs `DELETE FROM pins WHERE operation_id = ?op`, in the same transaction.
  - `pub fn pins(&self) -> Result<Pins, JournalError>`: empty for a schema below 2 (ruling 9). `Journal` stores `schema: i64`, read at open.
  - `pub fn prune_stale_pins(&mut self, fs: &dyn FileSystem, under: &[PathBuf]) -> Result<usize, JournalError>`: ruling 11.
  - `OrganizeRequest` gains `pins: Pins` and `include_hand_placed: bool`.
  - **Planner:** before anything else in `classify`, a file is skipped as `hand_placed` when it is not assigned, `!include_hand_placed` holds and `pins.is_hand_placed(path, stamp)`. Hand-placed files are never leftovers.

- [ ] **Step 1: Failing tests.**
  - In `tests/journal_pins.rs`:
    - `v1_journal_migrates_to_v2`: create a v1 file with the V1 SQL and `user_version = 1` → `Journal::open` succeeds and `pins()` is empty.
    - `pinned_move_done_writes_pin`: through `begin_operation`, `record_pending` and `mark_done(Some(stamp))`.
    - `unpinned_move_writes_nothing`.
    - `undo_deletes_pins`.
    - `reconcile_done_writes_pin`: a pending pinned action with the file already at the target; after `Session::open`, `pins()` holds it.
    - `prune_removes_changed_and_missing`.
    - `prune_keeps_pins_when_parent_missing`: the pin's parent folder is gone, as with an unmounted drive → kept.
    - `prune_only_under_given_roots`.
    - `read_only_v1_has_no_pins`: a v1 file opened with `open_read_only` → `pins()` is `Ok(empty)`.
    - `undo_of_pinned_op_leaves_no_pins`: apply a pinned move, build and apply the undo plan, then `pins()` is empty. No pin may exist at the original location either.
    - `pin_action_executes_and_pins`, and `pin_action_with_changed_stamp_fails_validation`.
  - In `tests/planner.rs`:
    - `hand_placed_file_is_skipped`.
    - `changed_stamp_is_not_hand_placed`.
    - `include_hand_placed_moves_it`.
    - `assignment_overrides_pin`.
    - `hand_placed_is_not_a_leftover`.
- [ ] **Step 2: Run** `cargo test -p dirust-core --test journal_pins --test planner`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `cargo test -p dirust-core`. Expected: PASS. The M1 journal and reconcile suites still pass.
- [ ] **Step 5: Commit** with message `feat(core): remember hand placements in the journal`.

---

### Task 6: Folder profile (core)

**Files:**
- Create: `crates/dirust-core/src/profile/mod.rs`, `crates/dirust-core/src/profile/shape.rs`
- Modify: `lib.rs`, `organize/planner.rs` (make `resolve_dir`/`DirError` `pub(crate)`), `organize/scan.rs`
- Test: `crates/dirust-core/tests/profile.rs`

**Interfaces:**
- Consumes: Tasks 3 and 5 (`DateSource::Name` is unused here; `Pins`), plus M2 `scan` and `effective_date`.
- Produces, in `profile/mod.rs`:
  - `pub struct ProfileRequest { pub source: PathBuf, pub recursive: bool, pub include_hidden: bool, pub exclude: Vec<String>, pub min_age: Duration, pub protected: ProtectedPaths, pub pins: Pins }`
  - `pub fn profile_folder(req: &ProfileRequest, fs: &dyn FileSystem) -> Result<FolderProfile, OrganizeError>`: real clock, time zone and dates.
  - `pub fn profile_folder_with(req, fs, now: SystemTime, dates: &DateFn<'_>) -> Result<FolderProfile, OrganizeError>`:
    - the same source errors and `RootIsProject` as `organize`;
    - a new `OrganizeError::ProtectedRoot(PathBuf)` when `protected.is_protected_container(source)`, mapped to the existing CLI code `protected`;
    - dates computed with rayon, with deterministic output.
  - **Subfolders without `-R`.** For each top-level folder skipped as `directory`, one `read_dir` counts its regular files (from the entry file type). Folders skipped as `opaque_dir` get `None`.
  - `#[doc(hidden)] pub fn group_shapes<'a>(names: impl Iterator<Item = &'a str>) -> Vec<ShapeGroup>`: the in-memory aggregator, for linearity tests.
  - `FolderProfile` (Serialize; every vector sorted as stated, full length):
    - `source: PathBuf`, `recursive: bool`
    - `totals: ProfileTotals { files, bytes, subfolders, hand_placed }`
    - `categories: Vec<CategoryCount { category, files, bytes }>`: all 8, in `Category::ALL` order
    - `extensions: Vec<ExtCount { ext, files }>`: count descending, then name
    - `years: Vec<YearCount { year: i16, files }>`: newest first
    - `no_date: usize`, `date_sources: BTreeMap<DateSource, usize>`
    - `shapes: Vec<ShapeGroup>`, `non_utf8_names: usize`
    - `subfolders: Vec<SubfolderCount { path: String, files: Option<usize>, opaque: bool }>`: count descending, `None` last, then path
    - `skipped: BTreeMap<SkipReason, usize>`
  - `ShapeGroup { shape: String, pattern: Option<String>, shape_generic: String, pattern_generic: Option<String>, files: usize, extensions: Vec<ExtCount>, values: Vec<WordValues>, examples: Vec<String> }` (ruling 14).
    - `WordValues { position: usize, distinct: usize, top: Vec<ValueCount { value: String, files: usize }> }`
- Produces, in `shape.rs`:
  - `pub(crate) fn tokenize(stem_nfc: &str) -> Option<Vec<Tok>>`: `None` when there are more than 128 tokens.
  - `pub(crate) fn display(...)` and `pub(crate) fn pattern(...)`, per spec §5.2 and planning ruling 2.
  - The group key is a `Vec<KeyTok>`, where `KeyTok = Digits(len) | Word | Lit(char)`.
  - **Examples** are the first 3 names in sorted order.
  - **Values** are grouped by the matcher's fold of the word, keeping the spelling of the first file in sorted order. Ties break by folded key.
  - **Shared words** follow ruling 14. Patterns over the limits are `None`.
- Hand-placed files count in every aggregate, and in `totals.hand_placed`.

- [ ] **Step 1: Failing tests:**
  - `categories_always_eight`.
  - `img_shape_shows_shared_word`: `IMG_0001.jpg` to `IMG_0003.jpg` → shape `IMG_####`, pattern `IMG_{n0:d4}`.
  - `varying_words_get_values`: `2023-05-12 Wedding.jpg` ×2 and `2023-06-01 Beach.jpg` → shape `####-##-## {word}`, `values[0].position == 0`, top `Wedding: 2`.
  - `generated_pattern_matches_every_member`: for each group in a 200-name fixture, `NamePattern::parse(pattern)` succeeds, has no issues, and `match_stem` holds for every example.
  - `literal_braces_and_hash_are_escaped`: the single file `a{b}#1.txt` → shape `a{{b}}###` (`{{`/`}}` for braces, `##` for the literal `#`, `#` for the digit), pattern `a{{b}}#{n0:d1}`, and the pattern matches the stem.
  - `long_stem_goes_to_long_group`: the stem `a-` repeated 70 times (140 tokens, 140 chars) → the `<long>` group, `pattern: None`.
  - `too_many_varying_runs_has_no_pattern`: two stems with 20 differing digit runs each → `pattern: None`.
  - `final_sigma_word_is_not_shared_unless_fold_equal`: `ΟΔΟΣ_1` and `οδος_2` → the generated pattern matches both stems.
  - `protected_root_is_refused`.
  - `non_utf8_counted` (linux).
  - `subfolders_counted_and_opaque_null`: without `-R`, a subfolder with 2 files and a `.git` folder → `files: Some(2)`, and the project gets `files: None, opaque: true`.
  - `years_and_sources`.
  - `hand_placed_counted`.
  - `group_shapes_handles_50k_in_memory`: 50 000 random 12-char names through `group_shapes`, with no files on disk. Assert the group count is ≤ 50 000 and that the work is bounded: total tokens processed is ≤ 50 000 × 13, from a debug counter. No wall-clock assertion.
- [ ] **Step 2: Run** `cargo test -p dirust-core --test profile`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** the same command. Expected: PASS.
- [ ] **Step 5: Commit** with message `feat(core): folder profile with name shapes`.

---

### Task 7: CLI — `organize --leftovers`, `--assign`, `--include-hand-placed`

**Files:**
- Modify:
  - `crates/dirust-cli/src/cli.rs`
  - `commands/organize.rs`, `commands/apply.rs`, `commands/mod.rs`
  - `output.rs`, `summary.rs`
- Test: `crates/dirust-cli/tests/cli_organize_m2b.rs`

**Interfaces:**
- Consumes: Tasks 3–5.
- Produces:
  - **Flags.** `Organize` gains:
    - `--leftovers` (bool);
    - `--assign <FILE>`, where `-` means stdin;
    - `--include-hand-placed` (bool).
  - **Reading the assignments.** `read_assignments(path: &Path) -> Result<Vec<u8>, CliError>` in `organize.rs`. It uses stdin when the path is `-`, otherwise `open_regular`. Either way it reads through `take(MAX_ASSIGN_BYTES + 1)`.
    - More than the cap → `invalid_assignments` with one `syntax` issue.
    - A non-regular path → `invalid_assignments` with a `syntax` issue.
    - Missing → `io_error`.
  - **Error code.** `ErrorCode::InvalidAssignments` (`invalid_assignments`, exit 2), with details `{"issues": [...]}`. Add `From<OrganizeError::InvalidAssignments>`.
  - **Pins:**
    - `organize` loads pins with `Journal::open_read_only(&dirs.journal_path())?.map(|j| j.pins()).transpose()?.unwrap_or_default()` before planning.
    - After the session opens (apply path only), it calls `prune_stale_pins(&RealFs)`. Errors there are ignored; this is housekeeping.
  - **Summary JSON.** It always has `rules: [{"index", "files"}]`. When given, it also has:
    - `assigned`, with `skipped` capped at 10, plus `skipped_total`;
    - `leftovers`, with `--leftovers`: relative `/`-joined paths, at most 500 entries and 64 KiB of paths, plus `truncated` and `unassignable`.
  - **Human output.** It prints a warning line, `rule N matched 0 files`, for every rule that matched nothing. With `--leftovers`, the list follows the preview.
  - **Approval.** `confirm::approve` ignores `auto_approve` when `plan.has_pinned_moves()` (ruling 19), which covers both `organize` and `apply`.
  - **`--assign -` with a TTY stdin** is `usage_error` (ruling 18).
  - **Stale pins** are pruned in `organize`, `apply` and `undo` after the session opens, under the plan's roots and dest. Errors are ignored.
  - **Leftovers** are sorted by their `/` string, which follows ruling 16.
  - **PTY helper.** `pty_run` moves from `tests/audit_m2_cli.rs` to `tests/common/mod.rs`, and `audit_m2_cli.rs` imports it. PTY tests are `#[cfg(unix)]`. When python3 is missing they skip, unless the env var `CI` is set, in which case they panic.

- [ ] **Step 1: Failing tests** (`common::Env`):
  - `leftovers_are_listed_relative_and_sorted`.
  - `leftovers_cap_and_truncated`: 600 files with no rule → 500 listed, `truncated: 100`.
  - `assign_from_file_and_stdin`.
  - `invalid_assignments_exit_2_with_issues`: two bad keys → exit 2, `error.code == "invalid_assignments"`, 2 issues.
  - `assign_plan_is_never_auto_approved`: config `auto_approve = true`, run in a PTY (python3 `pty`, as in M2) → the prompt still appears.
  - `apply_of_pinned_plan_asks`: the same check for `apply`.
  - `override_survives_recursive_rerun`:
    1. a `by-date` organize with `--assign` overriding a file to `Memories/X`, `--yes`;
    2. then `organize -R --yes` → the file is still in `Memories/X`, and `skipped.by_reason.hand_placed == 1`.
  - `undo_releases_hand_placed`:
    1. after `undo`, move the file back into `Memories/X` by hand, keeping its mtime;
    2. `organize -R --dry-run` → no `hand_placed`.

    That proves the pin was deleted, not just bypassed.
  - `dry_run_works_on_v1_journal`: replace the journal with a v1 file → `organize --dry-run` exits 0.
  - `assign_dash_with_tty_is_usage_error` (unix, PTY).
  - `include_hand_placed_flag`.
  - `zero_match_rule_warns` (human output).
  - `rules_counts_in_json`.
- [ ] **Step 2: Run** `cargo test -p dirust-cli --test cli_organize_m2b`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `cargo test --workspace`. Expected: PASS.
- [ ] **Step 5: Commit** with message `feat(cli): leftovers, assignments and hand placements in organize`.

---

### Task 8: CLI — `dirust scan`

**Files:**
- Create: `crates/dirust-cli/src/commands/scan.rs`, `crates/dirust-cli/src/profile_json.rs`
- Modify: `cli.rs` (`Scan`, `COMMAND_NAMES`, `after_help`), `main.rs`
- Test: `crates/dirust-cli/tests/cli_scan.rs`

**Interfaces:**
- Consumes: Task 6, and Task 7 (pin loading helper, reused).
- Produces:
  - `Command::Scan { dir: PathBuf, recursive: bool (-R), exclude: Vec<String>, no_examples: bool }`.
    - `include_hidden`, `min_age`, `exclude` and the protected paths come from config, as in `organize`.
    - Errors are the same as `organize`'s: `not_found`, `root_is_project`, `usage_error` for a bad glob.
  - `pub fn profile_json(p: &FolderProfile, no_examples: bool) -> serde_json::Value` in `profile_json.rs`. It applies:
    - the caps from Global Constraints and the 64-character string cut;
    - the 16 KiB budget: serialize, and while over budget, remove the examples of the last listed shape, then its values, then the shape itself, setting `budget_truncated`.

    The budget follows ruling 15. `no_examples` drops `examples` and `values`, and uses `shape_generic`/`pattern_generic` as `shape`/`pattern`. `source` stays.
  - `fn human_profile(p: &FolderProfile) -> String`, per spec §5.3, with the hint line.

- [ ] **Step 1: Failing tests:**
  - `scan_json_shape`: every spec §5.1 key is present; `categories` has 8 entries; `name_shapes[0].pattern` is present.
  - `scan_is_read_only`: the directory listing is identical before and after, and there is no journal file.
  - `budget_holds_for_hostile_names` (`#[cfg(unix)]`): 64 subfolders with 120-byte names, of which 16 are full of control characters on Linux, plus 2 000 files with 100-char unique names in 40 shapes → JSON `data` ≤ 16 384 bytes, with `budget_truncated: true`.
  - `small_folder_is_not_truncated`: `budget_truncated: false`.
  - `no_examples_leaks_no_names`: no file name from the fixture appears anywhere in stdout.
  - `scan_refuses_project_root`.
  - `agent_flow_round_trip`. The fixture is 6 `YYYY-MM-DD Event.jpg` files with two events, plus 2 `notes N.txt`, so `name_shapes[0]` has a `w0`:
    1. `scan --json`;
    2. write a template whose rule uses `name_shapes[0].pattern` with `w0` renamed to `event`;
    3. `organize --leftovers --dry-run --json --no-input`;
    4. write an assignment for each leftover;
    5. `organize --assign … --json --no-input` → exit 3 + `plan_file`;
    6. `apply plan_file --yes --json`;
    7. a second `organize -R --leftovers --dry-run --json` → `totals.moves == 0`, `leftovers.total == 0`, and the assigned files are counted as `hand_placed`.
  - `human_scan_has_hint`.
- [ ] **Step 2: Run** `cargo test -p dirust-cli --test cli_scan`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `cargo test --workspace`. Expected: PASS.
- [ ] **Step 5: Commit** with message `feat(cli): dirust scan folder profile`.

---

### Task 9: Docs, help and smoke script

**Files:**
- Modify: `README.md`, `docs/superpowers/plans/2026-12-14-dirust-roadmap.md`, `scripts/smoke.sh`, `crates/dirust-cli/src/cli.rs` (help text only)
- Test: `crates/dirust-cli/tests/cli_version.rs` (help contains `scan`, `--assign` examples)

- [ ] **Step 1: Failing test** `help_mentions_scan_and_assign`: `dirust --help` lists `scan`, and `dirust organize --help` contains `--assign` and `--leftovers` examples.
- [ ] **Step 2: Run** `cargo test -p dirust-cli --test cli_version`. Expected: FAIL.
- [ ] **Step 3: Write.**
  - **README**, section "Letting an AI design a structure". It covers:
    - the spec §2 flow;
    - the capture grammar table;
    - the ambiguity rule, with the `Acme_Corp` example;
    - date captures (fixed width);
    - the assignment file format and its issue codes;
    - "write `assign.json` outside the source folder";
    - the fallback-path note;
    - hand placements, and `--include-hand-placed`;
    - `--no-examples`.
  - **Roadmap:** a status column (M1 ✅, M2 ✅, M2b 🚧, the rest blank). Rewrite the M2b row: hand-written matcher, leftovers, assignments, pins.
  - **Smoke script**, steps 14–17:
    - `scan --json` has `name_shapes`;
    - `--leftovers` on a fixture;
    - `--assign` from stdin, then apply;
    - a re-run with `-R` keeps the hand-placed file.
- [ ] **Step 4: Run** `cargo test --workspace` and `bash scripts/smoke.sh`. Expected: PASS, and smoke prints `all steps passed`.
- [ ] **Step 5: Commit** with message `docs: AI-designed structures, roadmap status, smoke steps`.

---

### Task 10: Adversarial audit pass (separate auditor subagent)

The user requires this step: a separate auditor agent writes break-it tests. The implementer does not write them.

**Files:**
- Create: `crates/dirust-core/tests/audit_m2b_matcher.rs`, `audit_m2b_assign.rs`, `audit_m2b_profile.rs`, `audit_m2b_pins.rs`; `crates/dirust-cli/tests/audit_m2b_cli.rs`

- [ ] **Step 1: Dispatch** the auditor. Give it the spec's §13 review focus and the Review Focus above. Ask for tests only, with no production edits, each one named after the failure it hunts.
- [ ] **Step 2: Run** `cargo test --workspace --all-features`. Every failing auditor test is a bug. Fix it in production code, test first, and keep the auditor's assertions unchanged. A test whose setup is wrong is fixed only in its setup, recorded in a ruling.
- [ ] **Step 3: Run** `cargo clippy --workspace --all-targets --all-features -- -D warnings`, `cargo fmt --check` and `cargo deny check`. Expected: all clean.
- [ ] **Step 4: Commit** with message `test: adversarial audit suite for M2b` (plus `fix: …` commits for the bugs found).
