# dirust

Organize and clean directories (Downloads, Documents, Photos…) safely, from the
command line. Every change is planned first, approved, journaled to SQLite and
can be undone.

> **Status:** early development (milestone 1: safety core). Not ready for use yet.

- Human-friendly and agent-friendly: `--json` gives exactly one JSON document on
  stdout for every outcome; commands never block without a terminal.
- Never overwrites a file; moves across disks are copied, verified with BLAKE3
  and only then removed from the source.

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
