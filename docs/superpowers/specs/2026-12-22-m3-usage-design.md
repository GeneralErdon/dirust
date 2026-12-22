# M3: `dirust usage` — design and plan

Implements §8 of `2026-12-14-dirust-design.md`. The user asked to go straight
to what §8 already says, so design and plan share this one document.

## 1. Intent

See what takes space in a folder, as a person at a terminal or as an AI agent
that must not list every file. Read-only: no approval, no journal, no lock.

**Non-goals:** cleaning or suggesting what to delete (backlog, builds on M4/M5),
a full-screen view, an exclude flag, following symlinks.

**Anti-goals:** a total that silently leaves something out; output that grows
with the number of files; being slow on hundreds of thousands of files.

## 2. Approaches

| Approach | Trade-off |
|---|---|
| Reuse `organize::scan` | Skips hidden files, projects, bundles and `exclude` on purpose, which is where most space goes. Wrong numbers. |
| Recursive parallel walk | Shortest code; overflows the stack on very deep trees. |
| **Level-by-level walk into a flat list of folders (chosen)** | Folders of one level are read in parallel; totals are added bottom-up in a loop. No recursion, and the result does not depend on thread timing. |

## 3. What is counted

1. **Everything:** hidden files, projects, bundles, protected folders. The
   config is not read (`exclude`, `include_hidden` and a broken config have no effect).
2. **Size on disk** (`disk_bytes`) is what ranks and sums. Unix: `st_blocks × 512`.
   Windows: `GetCompressedFileSizeW` on `\\?\` paths (less than the length for
   compressed, sparse and cloud-only files; not rounded up to clusters); if it
   fails, the file length. File lengths are also summed, as `apparent_bytes`.
   **Not deducted:** btrfs compression and blocks shared by reflinks or APFS
   clones, which no cheap call reports. Deleting may free less than shown.
3. **Hard links** count once, for the first path: the shallowest, then in name
   order. Further names are only in `totals.hard_links`, not in `files` or any size.
   The key is device and inode. Unix only: on Windows each name counts.
4. **Symlinks** are never followed. Links, sockets and other special entries are
   `totals.other_entries`. Their size and the size of the folders themselves
   are `overhead_bytes`, so `disk_bytes = sum(categories) + overhead_bytes`.
5. **Other filesystems and btrfs subvolumes** inside are not entered (like
   `du -x`): it keeps `/proc`, network mounts and snapshots out. Only folders are
   checked, by `st_dev`. They are listed, never hidden. On Windows mounted
   volumes are reparse points, so they are `other_entries`.
6. **Unreadable** folders and entries are counted and up to 10 are listed, and the
   header then says "at least". The exit code stays 0: nothing was left half done. Entries that vanish during the walk are ignored.
7. The given folder may be a symlink; it is resolved first.

## 4. Command

`dirust usage <DIR> [--depth N] [--top N]`; `--depth` 0–100 (default 2, 0 = no
tree), `--top` 1–1000 (default 10).

- **Largest files:** the `top` largest by size on disk.
- **Largest folders:** by total size, the root left out. A folder is skipped when
  one direct subfolder holds 90% or more of it, because that subfolder says
  more. Folders can still be inside one another.
- **Tree:** folders down to `depth`. Under each folder, at most `top`, largest
  first; below the first level only those with at least 1% of the total. The
  rest are summed as "smaller". So the size is bounded by `top + 100 × depth`
  rows whatever the folder holds.
- Zero-size items are left out of both "largest" lists. Ties: walk order.

JSON `data` (paths relative to `source`, lossless codec):

```json
{"source": "/home/ana/Projects", "depth": 2, "top": 10,
 "totals": {"files": 3, "folders": 2, "other_entries": 0, "hard_links": 0,
            "disk_bytes": 24576, "apparent_bytes": 20000},
 "overhead_bytes": 8192,
 "own_bytes": 4096,
 "categories": [{"category": "video", "files": 1, "disk_bytes": 12288}],
 "largest_folders": [{"path": "a/b", "disk_bytes": 1, "files": 1}],
 "largest_files": [{"path": "a/x.mp4", "disk_bytes": 1, "apparent_bytes": 1}],
 "tree": [{"path": "a", "depth": 1, "disk_bytes": 1, "own_bytes": 1, "files": 1,
           "smaller": {"folders": 0, "disk_bytes": 0}}],
 "smaller": {"folders": 0, "disk_bytes": 0},
 "not_counted": {"unreadable": {"count": 0, "paths": []},
                 "other_filesystems": {"count": 0, "paths": []}}}
```

- `categories`: only the ones with files, largest first.
- `tree` is a flat list in display order, not nested: parsers limit nesting.
  `own_bytes` is what is directly in that folder plus the folder itself; the
  top-level one is the root's. `smaller` on an entry sums its
  subfolders left out by `top` or 1%; it is absent when the subfolders are
  beyond `depth`. The top-level `smaller` is the root's, absent with `--depth 0`.
- `totals.folders` leaves out the root and mount points, and includes unreadable folders.

Human output puts numbers first so odd or wide names cannot break the columns:

```
/home/ana/Projects: 48.2 GiB on disk, 312405 file(s), 41210 folder(s)

  21.0 GiB   44%  █████████░░░░░░░░░░░  smash-review/
   9.8 GiB   20%  ████░░░░░░░░░░░░░░░░    node_modules/
   1.1 GiB    2%  ░░░░░░░░░░░░░░░░░░░░  (14 smaller folders)
```

then categories, largest folders, largest files and what was not counted.

Errors: `not_found`, `io_error` (the folder itself cannot be read), `usage_error`.

## 5. Tasks

1. **Engine** `dirust-core/src/usage.rs`, `fsops::disk` (size on disk, file id):
   `measure(&UsageRequest { source, top }, &dyn FileSystem) -> Result<Usage, OrganizeError>`,
   `Usage::tree(depth, top)`. Tests in `tests/usage.rs`.
2. **CLI** `commands/usage.rs`, `usage_view.rs` (JSON and human). Tests in `tests/cli_usage.rs`.
3. **Docs:** README, roadmap (M2b ✅, M3 🚧, backlog), smoke steps.
4. **Audit:** a separate auditor writes break-it tests; then an independent review.

## 6. Review focus

- Hard links across folders: total right, same owner on every run.
- A chain of folders near `PATH_MAX`, and a folder with 50,000 subfolders.
- Names with newlines or escape codes, and non-UTF-8 names, in both outputs.
- Sparse files: ranked by what they take, not by their length.
- Empty folder: no division by zero, no `NaN`.
