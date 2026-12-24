# Native GRUB Linux query

`read-only-query.patch` provides a GNU GRUB query executable requiring
`--query-linux DIR` or `--query-permanent-linux DIR`; ordinary emulator operation is rejected.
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
- `selection`: `native\n` or `permanent\n`, selected by the operation argument.
- `configuration-paths`: NUL-terminated native configuration paths, in evaluation
  order, including repeated opens and aliases.
- `configuration-N`: the complete logical bytes of each configuration input,
  after native file filters and before native parsing.
- `environment-paths`: NUL-terminated native paths for observed environment
  objects, in result-index order. An empty file denotes no observed objects.
- `environment-N-original` and `environment-N-current`: the native block bytes
  before evaluation and after private saves, respectively.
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
runtime/parser errors, interactive input, disk writes, machine exits and kexec
options fail rather than entering an interactive shell or emitting successful
partial metadata.

The context is **EMU**, not EFI. Successful selection does not establish an
executable Linux image, EFI-conditioned evaluation, physical device availability,
firmware enrollment or activation. StartOS's generated graphical header,
conditional serial command and installer-device search are not supported by
this query. Each can reject before Linux selection; a plain-console header
fixture does not establish compatibility with an installed `grub.cfg`.
Filesystem-UUID searches also depend on native device availability, not merely
copied configuration files. Platform-loader additions such as `BOOT_IMAGE`
are not synthesized into `command-line`.

Environment operations reuse the native `load_env`/`save_env` block reader,
variable mutation and codec. Regular hostfs files are identified by device and
inode; hard links, symlinks and path aliases share one process-owned snapshot.
Native file wrappers retain that identity. Private saves preserve block size and leave source bytes unchanged;
subsequent hostfs reads, including
native verification, observe the private bytes. Independently identified files
remain independent even when their contents match. Native signature and
whitelist semantics remain in force. Unidentified disk-backed environment
sources reject rather than receiving a guessed identity; this is an unfinished
adapter, not an approved FDE configuration restriction.

`--query-linux` reports native state transitions, including one-shot evaluation,
without consuming live intent. `--query-permanent-linux` implements FDE's
[permanent-selection contract](../../../FDE.md) at the native variable owner:
`next_entry` reads as empty throughout evaluation, including after assignments,
unsets and environment imports. GRUB's exported read hook survives submenu and
`configfile` contexts. Native default/saved selection, argument expansion and
private `savedefault` effects remain authoritative. Original environment bytes
retain pending one-shot intent; the installed header does not consume it in the
permanent result. The two operation arguments are mutually exclusive. Callers
requiring permanent selection must require its explicit operation and result
value, not infer it from the chosen entry.

The caller must retain source content, identity and alias stability through
completion; the snapshots confer no reclamation authority.
The query is not installed or connected to FDE signing by this build fixture.
Private configuration remains separate from public `BuildSource` admission.

The native configuration reader captures each file into its complete native
`bufio` buffer before evaluation, then retains those same bytes in the result.
The parser reads that owned buffer, including for nested `source`, `.`,
`configfile` and compressed inputs. Parent files remain complete when a nested
configuration boots before its parent resumes. These records contain logical
configuration bytes, not original compressed representations or a complete
filesystem/provider inventory. They confer no EFI or signing authority.
Source stability through opening/filtering/capture and the process memory/output
budget remain the caller's obligations. Allocation or input-read failure cannot
commit a successful result. Failed environment reads return a negative byte
count without modifying the destination. Source descriptors remain owned by
native buffer teardown; result data survives their retirement.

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
no kernel, firmware or block device is booted or modified. Rejection cases
use the installed native graphical header and execute the serial/installer
script generators extracted from StartOS's `debian/postinst`. They establish
these compatibility limits, not successful installed-configuration evaluation.

The fixture also exports `grub-hostfs-read-test`. It compiles the actual hostfs,
query-snapshot and error owners against the same configured native kernel flags
and utility libraries. It directly exercises valid, empty and out-of-range reads
without replacing those owners or adding test hooks to the query executable.
