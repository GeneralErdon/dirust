# dirust MVP Roadmap

**Spec:** `docs/superpowers/specs/2026-12-14-dirust-design.md`

The spec covers several independent subsystems, so the MVP is split into milestones. Each milestone:
- lives on its own `feature/<name>` branch off `develop` and merges back through a PR (gitflow; GitHub account `GeneralErdon`);
- has its own detailed plan, written **just before** it starts so it builds on the real code of the previous milestones;
- gets its plan reviewed by the adversarial auditor before execution, and an auditor test pass during execution (spec §12);
- leaves `develop` green on Linux, Windows and macOS CI.

| # | Status | Branch | Delivers | Spec sections |
|---|---|---|---|---|
| M1 | ✅ | `feature/core-engine` | Workspace, CI, lints. Plan model + JSON codec, protected paths, filesystem layer (no-replace rename, verified cross-device move), SQLite write-ahead journal, apply lock, plan re-validation, executor with failure policy, crash reconciliation, undo of moves. CLI skeleton: `apply`, `history`, `undo`, `--json`, exit codes. | §3, §5.1–5.5, §5.8–5.10, §10 (partial), §12, §13 (CI) |
| M2 | ✅ | `feature/organize` | `scan`, `classify`, `metadata` (EXIF → created → modified), templates (TOML, built-ins, `globset` matching, sanitization, `template list/show/new/validate/path`), config file + `config get/set/path`, `auto_approve`, `organize` with `-R`, idempotency, duplicate-at-destination reporting, en/es folder and month names. | §5.6, §5.7, §6, §11 |
| M2b | 🚧 | `feature/ai-templates` | `dirust scan <dir> --json` folder profile (categories, extensions, date histogram, name shapes, capped examples) for AI-authored templates; name captures in templates (`match.name = "{supplier}_*.pdf"`), compiled to escaped, anchored `regex`. Design: `docs/superpowers/specs/2026-12-15-m2-organize-design.md` §2, §11. | §6 |
| M3 |  | `feature/usage` | `usage` (totals, top-N, per-category breakdown, tree with bars, `--json`). | §8 |
| M4 |  | `feature/dupes` | Trash layer (`trash` crate, macOS warning), `Trash` and `Restore` actions, PIN confirmation on the controlling terminal with timeout, pending approvals (`pending`, `approve`), `dupes` with inode grouping, deterministic `--keep`, apply-time keeper checks, VCS warning. | §3 (PIN), §5.4, §5.8, §7 |
| M5 |  | `feature/clean` | Per-OS cleanup catalog, env-var target validation, `Delete` action (no-follow, same filesystem), trash emptying with `unrecoverable` marking, `clean --list`. | §9 |
| M6 |  | `feature/assistant-i18n` | Interactive assistant (`dirust` with no args), full Spanish locale for CLI messages, `--lang`, system locale detection. | §1, §10, §11 |
| M7 |  | `feature/release` | `dist` release workflow (Linux x86_64/aarch64, Windows x86_64, macOS x86_64/aarch64, checksums, installers), README with usage and GIFs, `cargo-fuzz` CI smoke, first `v0.1.0` tag from `master`. | §13 |

Order rationale: M1 is the safety core everything else depends on. M2 makes the tool useful; M2b lets an AI design templates for a specific folder. M3 is small and independent. M4 introduces the first destructive action, building on M1's executor. M5 reuses M4's PIN flow. M6 and M7 polish and ship.
