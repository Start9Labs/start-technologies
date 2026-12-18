# AGENTS.md — confined-fs

`confined-fs` gives directory handles for trees another party controls, such as
backup targets. `CLAUDE.md` is a one-line `@AGENTS.md` import. See
[README.md](README.md) for the guarantee.

## Rules

- Every operation on a path inside an externally controlled tree (a backup target,
  or the backup-fs store on it) goes through `confined_fs::Dir`. A plain `std::fs`
  or `tokio::fs` path call there follows links planted by whoever controls the tree.
- Only `Dir::open` follows links, and only for a path the caller trusts — a mount
  point or a pinned path from `Dir::pinned_path`.
- Keep it portable: start-core compiles for Darwin, where every handle fails to open.

## Build & test (from the repo root)

```bash
cargo test -p confined-fs
```

`make backup-fs-test` runs these tests too.
