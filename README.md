# dirust

Organize and clean directories (Downloads, Documents, Photos…) safely, from the
command line. Every change is planned first, approved, journaled to SQLite and
can be undone.

> **Status:** early development (milestone 1: safety core). Not ready for use yet.

- Human-friendly and agent-friendly: `--json` gives exactly one JSON document on
  stdout for every outcome; commands never block without a terminal.
- Never overwrites a file; moves across disks are copied, verified with BLAKE3
  and only then removed from the source.

## Build

```sh
cargo build --release
./target/release/dirust --help
```

Requires Rust 1.99 or newer.

## License

MIT
