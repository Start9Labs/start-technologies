# Native GRUB Linux query

`read-only-query.patch` provides a GNU GRUB query executable requiring
`--query-linux DIR`; ordinary emulator operation is rejected.
Its parser, evaluator, menu selection, submenu scopes and file readers remain
GRUB's. Menu display and query share the native default-entry selector.
The Linux query loader retains the selected file and expanded arguments until
native `boot` invokes result capture. It uses the real shared command-line and
initrd assemblers, without executing a kernel.

## Result contract

The caller owns a fresh mode-0700 tmpfs directory and stable authorized inputs,
including their devices, mounts, aliases and contents, for the entire process.
The caller must supply bounded, isolated execution and secret-memory protection. The executable
must run separately from Rust; it carries GNU GRUB's GPL-3.0-or-later terms.

Success requires process exit zero and a complete version-1 result:

- `version`: `1\n`, written last.
- `context`: NUL-terminated compiled CPU and platform strings. This identifies
  the query engine, independently of mutable GRUB configuration variables.
- `chosen`: the native selected menu identifier, including submenu scope.
- `kernel`: bytes from the selected native file reader.
- `arguments`: NUL-terminated expanded `linux` arguments, including its filename
  and any empty arguments.
- `command-line`: the native shared formatter applied after the filename.
- `initrd`, when selected: native combined initrd bytes, including its padding
  and `newc:` handling.

Leaves are create-only mode 0600. A failed process can leave partial files;
the caller retains ownership and must discard that result. Standard output
carries no result or configuration chatter. Diagnostics go to standard error.
The query performs no terminal input or terminal-state mutation. Unhandled
runtime/parser errors, interactive input, environment saves, disk writes,
machine exits and kexec options fail rather than entering an interactive shell
or emitting successful partial metadata.

The context is **EMU**, not EFI. Successful selection does not establish an
executable Linux image, EFI-conditioned evaluation, physical device availability,
firmware enrollment or activation. Platform-loader additions such as
`BOOT_IMAGE` are not synthesized into `command-line`. Environment-writing paths,
including `recordfail` and `savedefault`, require faithful private-state handling
before production integration; a query error is not permission to skip them.
The query is not installed or connected to FDE signing by this build fixture.
Private configuration remains separate from public `BuildSource` admission.

## Build and verification

`build` is a source-directory command for the shared `with-debian-source` owner.
It applies the Debian quilt patch, regenerates the upstream build system and
archives the complete modified source, including its exact `compile` recipe.
It produces `startos-grub-query`, `startos-source.tar.gz` and `COPYING` in an
existing absolute output directory. `compile` uses GNU GRUB's native recipes
and has no dependency on a distribution `grub-emu` binary package.

The repository's fixture uses already acquired matching Debian source:

```sh
helix-build --output target/grub-query-source -- make start-os-grub-query-source
helix-build --input target/grub-query-source --output target/grub-query -- make start-os-grub-query-test
helix-build --input target/grub-query-source --output target/grub-query-arm64 -- \
  env DOCKER_DEFAULT_PLATFORM=linux/arm64 GRUB_QUERY_OUTPUT=target/grub-query-arm64 \
  make start-os-grub-query-test
```

The first command acquires authenticated APT source in a disposable root; it is
not needed when that source artifact is present. The query fixture installs
build dependencies from that local source's Debian control file. It builds the
same patch for each native architecture, exports the artifacts and exercises
those actual exported files in an unprivileged, read-only, network-isolated
container with private tmpfs. ARM execution on an x86 host uses the repository's
configured binfmt emulation. Test kernels and initrds are metadata-only files;
no kernel, firmware or block device is booted or modified.
