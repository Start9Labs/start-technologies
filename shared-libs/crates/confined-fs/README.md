# confined-fs

Linux directory handles for I/O in externally controlled trees, such as backup
targets. Relative lookups stay beneath the handle without following symbolic
links, and file I/O is limited to regular files. See [ARCHITECTURE.md](ARCHITECTURE.md).
