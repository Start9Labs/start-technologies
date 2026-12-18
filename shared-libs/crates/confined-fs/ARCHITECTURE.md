# Architecture — confined-fs

`Dir::open` starts at a caller-trusted path. Linux resolves relative paths with
`openat2(RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS)`. Existing files are located with
`O_PATH`, checked for regular-file type, and reopened by descriptor. Renames,
unlinks and directory creation resolve the parent first and act on the final
entry itself.

`Dir::pinned_path` lets a subprocess open the same directory while the handle
is alive. Callers release handles on a backing mount before unmounting it.
Non-Linux builds return `Unsupported` when opening a directory.
