# AGENTS.md — StartOS OS product

Operating rules for AI developers working in `start-os/`. `CLAUDE.md` is a
one-line `@AGENTS.md` import. See the root [AGENTS.md](../../AGENTS.md) for
monorepo-wide rules and [ARCHITECTURE.md](ARCHITECTURE.md) for how this product is wired.

## Layout

- `src/bin/startbox.rs`, `src/bin/start-container.rs` — the only Rust in this
  dir. They are thin entry points; backend logic lives in
  `../../shared-libs/crates/start-core` (crate `start-core`, lib `start_core`).
- `web/ui`, `web/setup-wizard` — Angular apps in the root Angular workspace
  (`angular.json` at the repo root). Run web commands (`npm run check:ui`, `npm run start:ui`, …)
  from the repo root, not from here. Each app's `FRONTEND.md` records its facts for the
  `start9-frontend` skill.
- `container-runtime/` — Node.js LXC runtime with its **own** AGENTS/CLAUDE;
  read `container-runtime/AGENTS.md` before touching it.
- `docs/` — the end-user mdbook (book "StartOS"), served at `/start-os/`.
- `build/` — OS image assembly (image-recipe, dpkg-deps, firmware) plus the
  `startbox`/`start-container` build scripts and the shell test suite in
  `build/tests/`; `debian/` — Debian control;
  `backup-fs/` carries its own build script. Systemd units + `services.slice`
  and `assets/` live directly in this dir; the shared build infra (root
  `build/`) and `apt/` are at the repo root.

## Build & test (run from the repo root)

- Compile the OS bins: `cargo check -p start-os` (or `cargo build -p start-os
--bin startbox`). Local `cargo check` is **linux-only** — CI also builds
  apple-darwin and aarch64/riscv64 musl; platform-specific changes can pass here
  yet break those.
- Regenerate TS bindings after any change to exported Rust types:
  `make start-core-ts-bindings`. Then rebuild start-core (`cd shared-libs/ts-modules/start-core && make dist`)
  and the SDK (`cd projects/start-sdk && make bundle`) before web/runtime type-checks —
  editing `shared-libs/ts-modules/start-core/lib/osBindings/*.ts` alone is not enough.
- Type-check web apps: `npm run check:ui && npm run check:setup`.
- Type-check the runtime: `cd projects/start-os/container-runtime && npm run check`.
- Build the UI: `make start-os-ui` (or `make start-os-uis` for ui + setup-wizard).
- Tests: `make test` (Rust + SDK + container-runtime + shell), `make start-core-test`, `make backup-fs-test` for all backup-fs library tests except the mount-based `/dev/fuse` suite, or `make start-os-scripts-test` for the shell suite under `build/tests/`.
- Focused GRUB/diagnostic coverage: `make start-os-grub-test` (requires `grub-common`, no root privileges). This target is included in `start-os-scripts-test`. Its `make start-os-grub-probe-test` prerequisite needs only Bash/POSIX shell tools and checks exact argument count/bytes, installed-root mapping, diagnostics and exit status without probing devices.
- Focused pre-reboot identity migration coverage: `make start-os-upgrade-identity-test` (Node.js and OpenSSL, no root privileges). Included in `start-os-scripts-test`.
- Native GRUB query component: `make start-os-grub-query-test` consumes the retained `target/grub-query-source/grub-query-source.tar.gz` source input and exports `target/grub-query/`. It builds GNU GRUB's native C query patch and tests the actual exported binary/source in an unprivileged, read-only, network-isolated tmpfs container. `DOCKER_DEFAULT_PLATFORM=linux/arm64 GRUB_QUERY_OUTPUT=target/grub-query-arm64` selects an ARM build/execution of the same recipe. Query records declare their compiled EMU context; they are not EFI evaluation, executable-kernel, signing or firmware proof. Source-directory build/result/caller-lifetime contracts live in `build/image-recipe/grub-query/README.md`; read it before changing that component. Native environment saves use process-private inode-identified snapshots with original/current byte reporting; source files remain unchanged and subsequent native reads/verification see private writes. Raw disk writes and unidentified non-host environment adapters reject. Native configuration parsing uses a complete owned `bufio` snapshot; ordered private records retain its exact logical input bytes, including sourced/compressed/repeated configurations. These records are not a whole filesystem/provider closure. EFI/capture/signing and one-shot product acceptance remain separate.
- Native GRUB source fixture: `make start-os-grub-query-source` exports `target/grub-query-source/grub-query-source.tar.gz` from the source package matching installed `grub-common` in a disposable Debian build root. This is authenticated source acquisition, not a completed query tool, selection test or firmware proof. The shared `build/image-recipe/with-debian-source` owner acquires matching signed-APT source/build dependencies and restores build packages/source configuration after the caller's source-directory command.
- Native MOK request owner: `make start-os-mokutil-test` builds the same modified Debian mokutil package as the image hook and runs the actual CLI/crypto/libefivar with its supported alternate file backend in an unprivileged container. `FDE_MOK_TEST_BINARY=<start-core-test-executable>` adds the ignored production request-owner cases; `FDE_MOK_TEST_PATTERN` narrows native test names. The source archive and package identity are checked after build-only packages are removed. The build fixture also induces a native package-build invocation failure, checks source/package cleanup, retries and requires completed-stage reuse; native account provisioning covers failed password setup, preserved UID/home, development/locked credentials and incomplete-home rejection. Kiosk re-entry preserves UID/home and replaces generated preferences without duplicating its login block; package installation is outside that file-state fixture. This covers opaque request preservation, authentication refresh, write-failure retry and rejection of an unpatched tool, not EFI NVRAM atomicity, Secure Boot or firmware enrollment. The fixture supplies a disabled SecureBoot variable in its private file backend, never a production boot assertion. No VM, kernel keyring or real firmware variables are touched. The image-only component is not installed by binary-only deployment recipes.
- UEFI dependency platform matrix: `make start-os-fde-deps-test` checks generic x86_64/aarch64 variants and excludes Raspberry Pi, Rockchip and riscv64. It is included in `start-os-scripts-test` and `make test`.
- Signed UKI packaging and PCR prediction: `make start-os-fde-uki-test` (requires Docker). This checks PE sections, signatures, tamper rejection, raw pre-phase PCR11 prediction, and failed-publication isolation; it does not establish executable Linux or firmware boot behavior.
- TPM policy software fixture: `bash projects/start-os/build/tests/fde-tpm-test.sh <start-core-test-executable>` runs isolated software TPMs for policy-reference bypass rejection, PCR mutations and boot-compatible signed-generation selection, including external stub inputs. Optional software-case names after the executable select only from its fixed software-TPM inventory; the memory-protection case still runs. Native bootstrap/projection coverage verifies fresh encrypted ciphertext remains inline at mode 0600 after private projection, while sealing uses an explicit tmpfs base. Pure cases reject a non-RAM sealing base before context creation and cover NUT/unknown permission-private files, non-searchable parent directories, aliases and fresh/resumed reserved-bootstrap replacement. It does not establish firmware or executable boot behavior.
- Kernel boot-lifetime fixture: `bash projects/start-os/build/tests/fde-boot-kernel-test.sh <start-core-test-executable>` requires Docker in an isolated test VM. It uses privileged containers and real device-mapper/mount state, not the build host. It covers native root-keyring retention across producer/private-session exit, denied nonroot reads, real LUKS1/2 resets from retained keys after unlock-process exit, read-only verity ownership, busy-reference rejection and native deferred mapper removal, native mapper-creation cancellation and abandoned-result cleanup, mount rollback/handoff, and PCR15/unseal ordering with fresh software TPMs; it is not UEFI/Secure Boot proof. Cancellation observes real `/dev/mapper` creation through inotify and uses fresh names through cleanup. The overlay kernel fixture also reuses the production mapping/mount owner rather than separate shell teardown. Both TPM fixtures share the container's `fde-tpm-run` startup owner. The privileged kernel wrapper shares the managed guest's `/dev` with its active udev owner; never run it on the build host.
- Native pre-unlock service lifecycle: `sudo bash projects/start-os/build/tests/fde-services-test.sh <start-core-test-executable>` runs only in an exclusive managed StartOS guest, never on the build host. It exercises actual PID1 target dependencies, native SSH service/socket conditions and port-22 listener suppression, restoration of the configured target and retirement of the bootstrap target. Its finite controller unit survives isolation; temporary IgnoreOnIsolate drop-ins prevent the guest's normal restart/shutdown hooks from firing during that test, then are removed. This is service-manager proof, not firmware/TPM/password-unlock boot proof. Filesystem tests cover original target/SSH intent, dangling links, interrupted restoration, authoritative replacement and rejected directory symlinks without privileges.
- Verified build-source kernel case: run the ignored `fde::boot::tests::verified_build_source_uses_public_providers_and_packaged_runtime_read_only` case in an isolated managed guest with `FDE_SOURCE_IMAGE` naming a genuine OS SquashFS containing the packaged container-runtime image. It signs and mounts the input through existing generation owners, measures PCR15, and admits public sources with absent boot-policy files afterward while boot selection still rejects that live state. It checks wrong-key/tampered-image rejection, public-only mapping ownership, genuine packaged Node/Acorn execution through `BuildSource::run_script`, stdin/stdout transport, command-failure scratch/mapping cleanup, EROFS/configuration exclusion and rollback without changing PCRs. The execution caller uses util-linux namespaces; `/` in an exported-image chroot fixture must be bind-mounted before submounts, matching the actual mounted OS root. It requires real kernel verity/overlay/loop mounts and a fresh software TPM through `fde-tpm-run`; it is not UEFI boot proof. Pure overlay identity, source/runtime containment and writable-mount alias rejection tests run without mount privileges. The source view does not perform the full native generator. The ignored `cancelled_source_admission_reclaims_completed_native_runtime_mount` case additionally needs `fde-native-mount-gate` installed as `mount` before `/usr/bin` on the test process PATH, with a fresh private `FDE_SOURCE_MOUNT_GATE` directory. That fixture runs the real `/usr/bin/mount`, then holds its return on a FIFO after the configured runtime mount succeeds. The case cancels admission in that actual post-syscall/pre-guard window, releases the command, and requires all dependent mounts and mappings to disappear. It is a real-kernel lifecycle test, not a fake mount or executable boot test.
- Reviewed initramfs transform: `node projects/start-os/build/tests/fde-initramfs-test.mjs <reviewed-provider-tree> <busybox-executable>` requires generated `init`/`scripts`/`conf`, reviewed packaged `usr/lib/udev/rules.d`, canonical `lib -> usr/lib`, one `usr/lib/modules/<kernel-version>` directory, and genuinely copied `usr/sbin/modprobe`/native-architecture libkmod providers. It checks exact contexts, rejection before mutation, terminal failure behavior under dash/BusyBox, command-scoped local-TPM transport/readiness failure ordering and native zero-timeout device absence, rule syntax using `udevadm verify` (systemd 257), and both CLI/shared-library module-command admission (kmod 34.2). The shell transport cases record readiness and observe the command environment, not product execution. The transformer requires Node 20.19+, Python 3's standard-library ctypes, and native dpkg metadata. Copied provider bytes must match the trusted query sources; source/candidate files must remain stable. The isolated Python bridge reports native configuration metadata without probing/loading modules; malformed configuration must still produce native error diagnostics. Helper/dependency closure and archive verification remain incomplete; ordinary initrd generation does not call it.
- Existing Node-runtime interoperability: `bash projects/start-os/build/tests/fde-node-runtime-test.sh <genuine-os-root> <genuine-node-runtime-tree> <reviewed-providers> [TPM-fixture-image]` uses the Node 20.19 runtime already shipped inside the container-runtime image. Its extracted tree must include `usr/bin/node`, native libraries and `usr/share/nodejs`: Debian externalizes some builtins to that absolute data path. Both genuine-source fixture wrappers share `fde-node-runtime-env.sh`, using the source GCC's native multiarch query for the runtime library directory rather than an architecture mapping. The fixture mounts those admitted files and genuine OS providers read-only, then checks library imports, real CLI/symlink execution, drift/argument rejection and the native archive/private-lifetime suites. The CLI is separate from `fde-initramfs-control.mjs`; no version-dependent main-module detection or alternate runtime distribution is required. These remain component tests, not a complete on-device generator.
- Generated archive provenance: `node projects/start-os/build/tests/fde-initramfs-archive-test.mjs` requires native `cpio`, `gzip` and `unmkinitramfs` (verified with cpio 2.15 and initramfs-tools-bin 0.148.4). It checks exact native-stream provenance, multiple/empty prefixes, truncation/checksum failures and appended archives omitted by native extraction. These are data-archive fixtures, not kernel or executable boot proof. Trusted-stream capture and image-builder integration remain incomplete.
- Original source admission: `node projects/start-os/build/tests/fde-runtime-sources-test.mjs <genuine-generated-provider-tree> <installed-initramfs-tools-prefix>` exercises shared context owners against original shared/private runtime providers, main/fragment/package configurations and native `hook-functions` before evaluation. Changed/unknown/symlinked contexts and generated ordering used as source reject. The adapted producer requires `FDE_ADMIT_SOURCES` before its first source operation; the callback is `fde-admit-initramfs-sources.mjs <private-config-directory>`. The test relocates genuine captured providers and installed package configuration into native source layouts and uses controlled boundary sentinels; it is not a full generator or executable boot test. Every supplied configuration fragment, including a masked shared fragment, needs a reviewed context. Native selection/precedence remains unchanged. Source trees/configuration must remain stable through native generation.
- Complete installed hook-profile regression: `node projects/start-os/build/tests/fde-bootstrap-hooks-test.mjs <genuine-complete-os-root>` checks the actual installed KMS/live/LVM/thin-pool hooks remain unchanged and absent from the private bootstrap profile while required native providers remain selected. It does not strip an ordinary initrd or relax generated-context admission; full native generation and firmware boot are separate checks.
- Native source-hook admission: `node projects/start-os/build/tests/fde-initramfs-hooks-test.mjs <genuine-hook-source-tree> <installed-initramfs-tools-prefix>` checks private source admission, package/configuration context drift, exclusions, integer AMD timestamp metadata and native prerequisite ordering. Source trees contain the reviewed core/udev/kmod/BusyBox/klibc/dmsetup/Btrfs hooks; Intel/AMD hooks and their default configuration are optional. `bash projects/start-os/build/tests/fde-early-firmware-test.sh <genuine-hook-source-tree> <installed-initramfs-tools-prefix> [TPM-fixture-image]` also requires actual microcode firmware, iucode_tool and cpio in those source trees. It generates native Intel/AMD data archives in an existing unprivileged fixture image and checks failed append, unsupported versions and missing-helper rejection. It never uploads firmware or executes a kernel; archive listings observe known native outputs, not arbitrary-archive safety. Public EARLY-prefix admission uses `fde-native-providers-test.sh <public-provider-root> <genuine-node-runtime-tree> <genuine-hook-sources> <fixture-image> fde-early-admission-test.mjs`; the provider root needs matching native iucode_tool, microcode firmware and default configurations. An authentic OS provider tree augmented with matching genuine Debian microcode packages is a component fixture, not a containing-image assertion. Cases compare actual native hook output, preserve absent optional hooks, reject missing/altered/truncated/appended/nonregular prefixes, restore native configuration PATH/umask and require reference cleanup after native failures. They load no firmware or kernel modules. `bash projects/start-os/build/tests/fde-native-providers-test.sh <genuine-os-root> <genuine-node-runtime-tree> <genuine-hook-source-tree> [TPM-fixture-image]` runs `fde-providers-test.mjs` under the packaged Node 20 runtime with genuine read-only OS `/usr` providers and matching `/etc` data. The runtime tree includes native libraries and externalized builtin data. It prepares the private hooks and runs BusyBox/klibc assembly, then production copied-provider admission before copied command execution. Enabled/disabled cases cover source bytes/modes, relative aliases, precedence, exclusions and native errors. Genuine executable substitution/relocation, permission changes, unsupported/redirected/escaping aliases, absolute build-directory links and special files reject passively. Missing native shared dependencies, interpreter aliases and the klibc interpreter reject after identity admission, with private reference cleanup. Dependency selection uses pinned source `copy_exec`; source `readelf` provides interpreter and declared-dependency metadata without candidate execution. Declared dependencies must resolve successfully through source `ldd`, including its zero-exit unresolved-library diagnostics. A genuine runtime Node binary outside the fixture's library search path establishes rejection without a fabricated ELF or loader; static/klibc cases retain native handling. Metadata-query, inherited-environment exclusion and native copy-failure cases cover the source owner. Native `ldconfig` configuration/cache coverage also uses the provider suite: the reviewed producer's source configuration copy and genuine provider corpus generate the cache, then `admitLinkerCache` independently regenerates a private expected cache without candidate execution. Main/fragment/extra native-selected configuration changes, preload, cache corruption/full-source substitution/staleness, links and absence reject; cleanup and unchanged candidate bytes/modes/aliases are asserted. Public-bootstrap configuration admission also checks canonical source `/etc` bytes/modes and native-generated filesystem tables, while preserving the separately authorized private-config scope. The native `fde-configuration-test.mjs` file covers udev/NSS/table mutations, redirects, permissions and reference cleanup. Linker-owned paths come from that owner rather than a second list. Complete runtime search/NSS/plugin closure remains separate. `FDE_NODE_TEST_PATTERN` narrows named cases with the packaged Node's native test selector; unmatched cases are skipped, not evidence. Optional `test-file...` arguments after the fixture image select scoped suites; the default runs both provider and module files. The same wrapper also runs `fde-modules-test.mjs`; the genuine OS root must contain one complete kernel module tree with modular TPM drivers. Native collection/depmod assemble the real TPM family, then production `admitKernelModules` checks source module identity, native subset metadata and native dependency requirements under effective configuration without insertion. The shared CLI/libkmod configuration owner admits query providers, rejects commands and supplies the same precedence-ordered paths used by control hardening. Source `modprobe --show-depends` preserves configured soft dependencies; `--ignore-install` would suppress them. Present/missing configured soft dependencies and rejected install commands have focused regressions. The shared standard-library ctypes bridge reads effective weak dependencies from the admitted source libkmod; available source paths must be present, unavailable optional dependencies retain native semantics, and every copied subject is queried without a custom graph traversal. Native weak-dependency presence/absence, transitive requirements, cycles and directory precedence have regression coverage. Genuine module substitution, mode changes, text/binary index mutation, missing raw/generated metadata, special files, aliases, version mismatch and a missing dependency despite regenerated indexes reject; private reference cleanup is asserted. Canonical traversal/single-kernel selection and file comparison are shared with existing control/provider owners. Included genuine firmware assembled by native `add_firmware` uses the existing provider identity owner; substitution, relocation and wrong-role aliases reject. Module admission also calls the pinned native source collector into a private requirement tree. Genuine ATH9K modules/firmware exercise selected-input presence, missing firmware despite complete indexes, and a real blocked firmware destination whose native successful exit still emits copy diagnostics. Diagnostics reject; source absence remains optional. Root-alias copying is shared with linker-cache admission. Native built-in firmware collection shares the reference and candidate checks. Selected-copy failure, already-copied inputs, optional absence and context drift have focused native regressions. The packaged x86_64 kernel has no built-in firmware declarations; these regressions use genuine firmware/helper calls, not a nonempty built-in-kernel case. Configured-alias/request coverage and full generator admission remain separate. It uses an existing unprivileged container without added capabilities, block devices, module loading or TPM access; real null/entropy devices are bound read-only and the copied runtime's scratch mount permits execution. It does not run full initramfs generation or establish complete closure/boot authority.
- Native producer adaptation: `node projects/start-os/build/tests/fde-initramfs-producer-test.mjs <installed-initramfs-tools-prefix> <reviewed-provider-tree>` requires the installed `usr/sbin/mkinitramfs` and `usr/share/initramfs-tools/hook-functions` sources plus the preceding native tools. It checks exact source admission and executes the adapted native packaging tail, including the real transformer callback and private capture/error paths. Its `withPrivateInitramfs` cases verify one fresh private workspace through generation, verification and consumption, with cleanup after success or failure at every boundary. The data-archive producer remains responsible for admitted sources/closure and joined writers; the scope does not authenticate an arbitrary producer or supplied manifest. Three additional cases require `FDE_KERNEL_PROCESS_TEST=1` in an isolated managed guest with namespace privileges and `/` mounted. They call the production `runNativeProducer` through real util-linux PID/mount namespaces and verify detached `setsid` writers end before native data-archive consumption or producer-failure cleanup. Producer chatter stays on stderr while a real tar stream remains intact on stdout. They are skipped in the unprivileged suite; skips are not verification. The genuine packaged Node 20 runtime supports these cases. This does not run the entire generator or establish boot behavior; system providers remain unchanged.
- Native unsigned profile assembly: `sudo unshare --mount --propagation private -- bash projects/start-os/build/tests/fde-generation-test.sh <genuine-os-squashfs> <current-build-lib-scripts-directory> <existing-output-directory> <public-boot-descriptor>` runs only in an exclusive managed guest. It mounts the genuine public image and its packaged runtime read-only, uses real bounded devices/proc/private scratch, and executes the changed assembler against those providers. The current source scripts bind separately under private scratch for component verification; this is not proof that an older image contains or admits the changed entrypoint through `BuildSource`. Actual native hooks, required-module copying, provider/dependency/module/linker/control admission and captured gzip archive verification run before output. The fixture checks required tools, exact caller-supplied descriptor bytes in native extraction, removal of ordinary routes, omission of the empty unmatched CD rule without modifying source, and native resolution of every runtime-required module. Its negative case removes modular `dm_verity` from a private extracted candidate, regenerates genuine subset indexes and requires the production boot-module guard to reject. Source images remain unchanged; temporary mounts unwind strictly and baseline mappings remain untouched. It is not executable firmware/TPM boot or signing/activation proof. Empty/missing runtime configuration and EARLY/plugin closure still need their production admission owners.
- Authorized configuration generation: run ignored `fde::generation::tests::authorized_configuration_uses_prospective_native_inputs_and_redacts_before_signing` only in an exclusive managed guest with `FDE_SOURCE_IMAGE` naming a genuine public OS SquashFS. Its test-only composition exercises production `capture_configuration` and projection/signing primitives, not the enrollment coordinator. Real verity/loop/OverlayFS and util-linux namespaces establish native prospective Include/NSS/OpenSSL behavior, projection before manifest signing, source-independent legacy plans and cleanup after query failure/deadline expiry, including a real nested data mount and blocked read. The `disk::mount::filesystem::bind::tests::recursive_readonly_bind_preserves_source_and_retires_nested_mounts` ignored case additionally checks nested EROFS/source writability, readonly/writable attachment teardown and idmapped-wrapper tree ownership in the same managed guest. The data fixture proves placement/ownership rather than encryption, and the legacy file operation is not durable EFI activation proof. The ignored `disk::mount::filesystem::bind::shared_tree_tests::shared_staging_retirement_preserves_source_and_live_peer_mounts` case requires genuine `STARTOS_TEST_USERNS_HELPER` (the guest `/usr/bin/startbox` applet), shared native tmpfs children and nonempty idmaps. It checks actual staging retirement, retained cache users, late source propagation to writable peers, private readonly views and source preservation after recursive teardown. Run in the managed guest's initial mount namespace, not a private outer namespace. The case also checks empty-idmap late propagation, nonempty-idmap mounted-child retention and readonly enforcement. The ignored `disk::mount::util::tests::{recursive_file_bind_retirement_preserves_source,lazy_attachment_and_overlay_root_retirement_preserve_shared_source_children}` cases cover real nonempty-idmapped file binds, direct lazy detach and the actual `OverlayGuard` teardown owner used by LXC. They establish kernel/owner behavior, not end-to-end LXC service behavior. `sudo bash projects/start-os/build/tests/fde-mount-namespace-test.sh <test-executable>` requires an exclusive managed guest's native shared root and systemd. It creates a real pre-existing ProtectSystem/PrivateTmp namespace and checks published readonly/writable rootfs, dependency and nested cached staging copies disappear from that actual PID's mountinfo while source data survives. Its fixture lives under `/var/lib`, not masked `/tmp`; it stops its transient unit on every exit. The source image and baseline device mappings remain unchanged. Public `BuildSource` shares bounded execution mounts and namespace setup without importing private configuration/data or losing its separate network namespace.
- Public descriptor preparation: core `fde::boot::tests` derives version-2 exact-rootfs-digest and verification-key anchors from an actual prepared generation and runs `build/tests/fde-descriptor-test.mjs` through the same test container. Native CPIO/gzip data archives cover exact bytes/mode, create-only leaves, empty input and ancestor confinement without privileges. These are data/owner checks, not full generator or firmware proof. The image-input prerequisite test includes the shared descriptor path.
- Public boot-provider selection: `node projects/start-os/build/tests/fde-boot-inputs-test.mjs <genuine-extracted-public-os-root>` checks the real selected kernel/os-release and rejects missing, redirected and ambiguous providers without executing a kernel or requiring privileges. Core `fde::public_image::tests` cover actual GNU POSIX tar transport, create-only roles, appended/trailing data rejection and private-namespace/inherited-lease command construction. `os_overlay::public_source::workspace_tests` cover retained hardlinks, nonrecursive workspace removal and redirect rejection. `util::file_lock_tests` use actual shell children to verify inherited leases survive both guard drop and explicit release. `os_overlay::public_source::tests` use native gzip/Zstd metadata-only SquashFS fixtures, real signatures and filesystem hard links to cover offline retention, current signer/complete-byte checks, independent running/pending/stored-image/published-generation roots, private-repack exclusion, current-policy rechecks, fail-closed metadata inspection, unpublished-staging admission, independent dependency retirement, signature refresh, interrupted publication and temporary-alias safety without privileges. These fixtures are not runnable OS images. The ignored `shell_space_admission_prunes_public_sources_with_the_native_owner_and_lease` and `shell_pruning_keeps_old_tools_without_a_cache_and_rejects_unsupported_cached_state` cases require actual built binaries in `FDE_SOURCE_GC_STARTBOX` and `FDE_SOURCE_GC_OLD_STARTBOX`; run them explicitly with `--ignored`. They invoke the actual product applet/shared shell space-admission owner in private fixture directories under a genuine inherited file lease, preserving native byte paths and separate running/pending roots. An actual older binary establishes cache-absent compatibility and refusal before pruning unsupported retained state. The ignored `os_overlay::public_source::tests::retention::shell_retires_public_alias_before_rechecking_capacity_after_image_deletion` case invokes the same actual product and script under a controlled capacity observation: it verifies real native-image/cache-alias retirement before the next loop check, not measured filesystem free space. No privileged mounts or VM are needed. `make start-os-image-inputs-test` checks product build prerequisites retain embedded protocol/platform inputs. `sign::commitment::blake3::tests` and `registry::asset::tests::blake3_asset_download_checks_the_complete_http_body` cover the shared exact-length contract for native files, unknown-length streams and HTTP. Existing update signature tests exercise the reused OS-asset verifier. These do not establish the new producer entrypoint's presence in an older image, full generator closure or signed boot behavior.
- Native abandoned-preparation recovery: `STARTOS_TEST_MANAGED_GUEST=1 bash projects/start-os/build/tests/fde-orphan-test.sh <test-executable> [test-name...]` requires an exclusive managed guest's mount facilities. It rejects mounted staging before deletion, verifies escaped-path subtree teardown, rejects uninspectable native-byte mount metadata, preserves published mounts and checks a busy temporary mount keeps its contents after failed teardown. Each case runs in a private mount namespace; the wrapper validates its fixed executable inventory and selectors before running. Core pure/file cases cover real abandoned preparation, reserved-name/type admission, native libmount decoding and unpolled teardown. These are scoped filesystem/lifetime checks, not private-reference sweeping, boot or firmware proof.
- Native public-source lifecycle: `STARTOS_TEST_MANAGED_GUEST=1 bash projects/start-os/build/tests/fde-source-stage-test.sh <test-executable> <current-startbox> <genuine-pre-v2-source-image> <current-build-lib-scripts>` requires an exclusive managed guest's actual device-mapper/mount/namespace facilities. It checks stale reserved-mapping/mount recovery, preserved unrelated mappings, descriptor exclusion with retained standard I/O, and genuine old-image worker failure without leaked private mounts. The old image does not contain the v2 producer; this is failure/teardown evidence, not current-entrypoint admission or full generator proof. The wrapper validates its exact test inventory and uses the shared image-store/cache owner for cleanup; it never replaces the installed binary, touches firmware or reacquires the source.
- Native bootstrap-profile selection: `bash projects/start-os/build/tests/fde-profiles-test.sh <test-executable>` uses an unprivileged NetworkManager 1.52.1 container with no capabilities, an isolated network and private D-Bus. Cold native keyfile selection verifies duplicate-UUID intent survives raw profile transport and nanosecond-mtime restoration; a control that discards timestamps selects the wrong profile. Temporary credentials stay on container tmpfs. This does not prove connection activation, firmware or complete credential-copy reclamation.
- Native isolated metadata view: `STARTOS_TEST_MANAGED_GUEST=1 bash projects/start-os/build/tests/fde-root-view-test.sh <test-executable>` runs in an exclusive managed Linux guest with real OverlayFS/atomic private-clone support (Linux 6.15+), never on the build host. It checks merged lower/upper symlink/hardlink references, exclusion of existing and later source submounts, read-only access with a writable/live source, recursive data-view children, nonattaching eligibility and owned teardown. Configuration-reference validation rejects a missing backing and retires its metadata views on failure. The optional `fde::capture::tests::published_references::native_configuration_union_retains_published_gzip_and_zstd_without_boot_authority` selector additionally requires native `mksquashfs`; it verifies independent mounted-base/running/working/published/stored-image/selected-next union through real gzip/Zstd kernel mounts, actual OverlayFS masking of a base reference, unknown/corrupt-root rejection and teardown without granting image execution authority. Native stored-image enumeration and ordinary oldest-unselected pruning share the shell owner's NUL-delimited byte paths. The unoptimized native metadata fixture defaults to an 8 MiB test-thread stack; production optimization remains unchanged. Optional `os_overlay::rootfs_pin_tests::native_rootfs_retention_crosses_readonly_image_and_writable_config_bind_views` requires its owned root on Btrfs; it checks cross-bind hard-link refusal, generation-owned bytes through the shared copy owner, source unlink and strict view cleanup. Published-image metadata includes retained rootfs and overlay without boot-authority filtering. Optional `disk::mount::guard::source_reservation_tests::native_source_removal_rejects_residual_cache_mounts_and_uninspectable_subtrees` checks cached bind mounts with no Rust cache guard, residual descendant mounts, invalid native-byte mount metadata, preserved source contents and exclusion of new cached mounts through writer-reservation release. Independent aliases and open handles remain separate lifetimes; this is not complete FDE reclamation authority. Pure/file cases cover native-byte references, canonical backing parents, malformed targets and unresolved/cyclic hardlinks without opening regular-file contents. These establish metadata/lifetime behavior, not a complete backing-retention graph or erasure.
- Native configuration read epoch: `STARTOS_TEST_MANAGED_GUEST=1 bash projects/start-os/build/tests/fde-capture-test.sh <test-executable> <genuine-built-startbox> <genuine-source-image> [test-name...]` runs only in an exclusive managed StartOS guest. Real Btrfs/loop/OverlayFS, PID1 and cgroup-v2 establish filesystem writer exclusion, cached PatchDB-reader liveness, native byte-path SSH discovery, saved-profile capture retained across thaw, profile-read-failure restoration, projection after thaw, helper/requester-process-death cleanup and restoration of preexisting readonly intent. The requester-death case also kills its launcher process group, rejects image-store competitors on the frozen fixture filesystem while capture and native stop-post restoration remain active, then admits them after unit completion. Prospective SSH queries exclude supplied standard input; the unit's input descriptor retains its kernel lease through PID1. `FDE_IMAGE_SCRIPTS` selects current native image scripts for that component fixture (defaults to the installed scripts); a thin nonblocking adapter delegates to the real flock to distinguish kernel exclusion from a frozen-filesystem open. The stop case places a real blocked writer in the operation's control group and requires thaw before descendant teardown waits. The native remount case checks preserved nosuid/nodev/noexec/noatime and actual raw-alias EROFS/RW behavior. The native cleanup-retry case induces a real PID1 stop refusal, retains mutation admission with cached reads live, then kills its owned main process and requires genuine stop-post restoration before writes resume. The capture case includes independent running, published, stored-image and outside-namespace selected-next references whose data backings and image files reside on the frozen Btrfs fixture. Selection resolves before freeze; native capture validates its filesystem membership and reads through an owned read-only parent. Those are kernel/controller tests, not firmware or hardware-eligibility assertions. The wrapper owns fixture mounts and unit cleanup without replacing the guest's installed binary or data. Fixture data placement is not encryption, public-only image provenance or firmware proof. Source-image component evidence does not establish a current-head image or complete FDE enablement.
- Exported-root boot fixture: `STARTOS_TEST_MANAGED_GUEST=1 bash projects/start-os/build/tests/fde-boot-native-test.sh <test-executable> <exported-fde-tpm-root> [test-name...]` is the native managed-guest alternative when Docker is absent there. Export the complete image from `fde-tpm-build-image.sh`; do not install around guest package guards. Each case has a private mount/PID namespace, fresh RAM for runtime/temp/shared-memory/canonical TPM workspaces and joined software TPM/broker children. The wrapper retains the guest's real `/dev`/udev and a readonly sysfs view. It rejects leaked owned verity mappings after success and retires only newly created fixture root/config mappings after failure, preserving the initial inventory. The exported root must remain traversable by its native daemon users; protect the enclosing staging directory instead. The default focused case verifies authenticated boot configuration survives credential-handoff deletion; the credentials case verifies native sealing, encrypted-envelope insertion and tamper rejection. This is kernel/software-TPM component evidence, not firmware, physical TPM or full-image proof.
- Native FDE tool assembly: `bash projects/start-os/build/tests/fde-initramfs-tools-test.sh <genuine-startbox> <installed-hook-functions> [TPM-fixture-image]` uses an existing image built from `fde-tpm.Dockerfile` and native initramfs-tools 0.148.4 `copy_exec`. It executes the genuine product/verifier/TPM tools in the copied chroot, checks package-owned aliases, real userspace verity success/tamper rejection, environment-selected device-provider loading and rejected alias/package drift. It checks the actual native module collector's TPM-family request; full kernel module copying/loading is outside this fixture. The fixture adds no capabilities or block devices, performs no mapper operations and never accesses a TPM; its TPM path deliberately does not exist. Kernel CSPRNG devices are bound read-only into the chroot. It neither runs the full generator nor establishes executable boot. The hook is not installed for ordinary initrds; full closure and executable boot verification remain unfinished.
- Native kernel-module copying: `bash projects/start-os/build/tests/fde-native-modules-test.sh <genuine-target-root> <genuine-startbox> [TPM-fixture-image]` requires an authenticated, extracted x86_64 target with one kernel, its real module tree/metadata, native `dracut-install`/kmod and initramfs-tools providers. The tested target is the master 44a6f80 x86_64 image, kernel `7.2.12+deb13-amd64`, with modular ST33 core/I2C drivers. The fixture runs the production hook and native collector/dependency copier, compares all copied TPM module bytes and checks native depmod/modprobe dependency resolution. Source inputs are read-only and retain their hashes. It neither inserts modules nor boots the kernel; no added capabilities, TPM or VM is used.
- Password-retirement interoperability: `bash projects/start-os/build/tests/fde-luks-test.sh <start-core-test-executable>` exercises real LUKS1/LUKS2 keyslots, replacement headers and persisted account transactions in an unprivileged Docker container. It resumes partial retirement using the new password alone, and reopens a genuine PatchDB after interrupted installation/committed retirement before accepting a different password through retained keys. The account case checks native SHA-512-crypt credentials for both console users in the active and saved shadow files: pre-commit failure retains the old credential; post-commit retirement failure synchronizes the new one while preserving the original error. Optional test names after the executable select scoped cases. `ssh::tests::real_host_key_query_excludes_inherited_runtime_overrides` uses native OpenSSH/OpenSSL and the fixture's system identity to check Include/NSS expansion, quoted/native-byte paths and inherited runtime-override exclusion. Its failing control establishes that OpenSSL initialization precedes query output; this is not prospective-root admission or signing proof. The private RAM fixture permits executable native failure wrappers and bounds each case to 420 seconds. `disk::fde::tests::real_default_authority_{luks1,luks2}_survives_password_changes_and_partial_retirement` additionally checks original DEFAULT authority across administrator replacement, partial retirement, slot-ID reuse, native header recovery and unchanged volume keys. This is native credential lifecycle proof, not durable EFI activation proof. Regular-file fixtures stub `fstrim` and do not establish hardware discard behavior.
- Pending-enable administrator recovery: `sudo bash projects/start-os/build/tests/fde-enable-test.sh <test-executable> <exported-fixture-root> [test-name...]` requires an exclusive managed guest, never the build host. The fixture root is the complete exported image built by `fde-luks-build-image.sh <image-ID-file>`, not a modified StartOS image. The wrapper supplies native proc/entropy and private RAM mounts through util-linux/chroot, preserving the initial user namespace's real root keyring. Genuine ukify identities, file-backed LUKS1/2 and PatchDB reopen cover partial installation, changed account passwords, missing key-cache recovery without prior plaintext, later new-password-only resets, stable retry, DEFAULT/manual-slot survival and unchanged raw keys. `fstrim` remains a fixture stub, not discard/EFI/reboot proof. The default runs both formats with 420-second bounds; selected names can exercise affected native password/header callers in the same fixture. When native provider/container tools are unavailable, export the repository fixture on the build host and transfer it without bypassing StartOS package-install protections. Image production is shared with unprivileged password fixtures; no keyring test runs on the build host.
- Native pool reclamation/import retry: run ignored `disk::main::tests::real_pool_creation_and_import_retry_preserve_unrelated_mappings` only in an exclusive managed StartOS guest with loop/LVM/device-mapper privileges. Genuine PV/VG/LV and stacked linear mappings establish busy-holder rejection before overwrite, successful target reclamation, ordinary import retry with an existing LUKS mapping, and unchanged readable unrelated mappings. The ignored `disk::fde::tests::real_failed_enrollment_restores_only_uncommitted_preexisting_zram` checks real ZRAM restoration only for prior active state without persisted authority. Both clean their native resources; neither is firmware proof or a build-host test.
- Backup helper integration: `cargo build -p startos-backup-fs --bin startos-backup-fs`, then `bash projects/start-os/backup-fs/test-cli.sh target/debug/startos-backup-fs`. Requires Linux FUSE mount privileges, `fusermount3`, Node.js, and `attr`.
- Legacy helper interoperability: `bash projects/start-os/backup-fs/test-legacy-interop.sh <current-helper> <format-1-helper>` exercises old/new FUSE writes and reads before explicit conversion. Build the old helper from the pre-PR revision pinned in `backup-fs/testdata/generate.sh`; the test requires the same FUSE privileges and tools as helper integration. The old helper also needs `io_uring` syscalls, which Docker's default seccomp profile denies.
- Migration capacity regression: after building the helper, `bash projects/start-os/backup-fs/test-migration-space.sh target/debug/startos-backup-fs`. Requires Docker; its isolated 3 MiB tmpfs has no room for a second copy of the legacy objects.
- Migration replacement-order regression: `bash projects/start-os/backup-fs/test-migration-durability.sh target/debug/startos-backup-fs`. Requires Docker and installs `strace` in a disposable container to assert file-sync/rename/directory-sync ordering for actual legacy in-place replacements.
- Format: `make start-os-format` / `make start-os-format-check` (Rust only);
  TS/web/container-runtime formatting runs through `make web-format` (root
  prettier config).
- Regenerate `start-container` man pages (committed under `man/`):
  `cargo test -p start-core export_manpage_start_container`.

## Gotchas

- **UIs are embedded into `startbox` at compile time** (`include_dir!`), so the
  web build must precede the Rust build — use the `Makefile`, which encodes the
  ordering, rather than running `cargo build` against a stale `web/dist`.
- **`unshare-userns` must stay a multi-call applet**, not a CLI subcommand: it
  calls `unshare(CLONE_NEWUSER)`, which the kernel rejects on a multi-threaded
  process. See the comment in `src/bin/start-container.rs`.
- **One prettier config.** All TS (web, container-runtime) is governed by the
  root `.prettierrc.json` + `.prettierignore`; run prettier from the repo root
  so the ignore applies (`__fixtures__/` etc. must stay unformatted). Don't add
  per-component prettier configs or scripts.
- **Don't edit generated binding files** like
  `shared-libs/ts-modules/start-core/lib/osBindings/index.ts` — regenerate them
  with `make start-core-ts-bindings`. `projects/start-sdk/s9pk.mk` is _not_
  generated: it is hand-maintained build plumbing that ships inside the
  published SDK, so its "DO NOT EDIT" header addresses package authors reading
  their `node_modules` copy, not this repo. Edit it here — and treat it as a
  public contract, since every package's build imports it
  ([`projects/start-sdk/AGENTS.md`](../start-sdk/AGENTS.md)).
- **Ask before destructive `make` recipes** — `update*`, `reflash`, `wormhole*`,
  image flashing, and `make clean*` consume hours/disk and may touch a live
  device.
- **The UI's `manifest.webmanifest` is rewritten before it is served** —
  `RpcContext`'s router replaces `name` and `short_name` with the server's
  hostname. Keep it out of `ngsw-config.json`: an asset group makes the service
  worker hash-check it against a body it never receives and drop out of service.
- **The `beta` feature forwards to `start-core`'s `beta` feature**, which
  selects the beta registries a new server connects to and takes StartOS
  updates from.
- **`web/patchdb-ui-seed.json` seeds only UI-owned state.** The backend never
  reads or writes `public.ui` outside migrations; state the backend needs
  belongs in a typed `serverInfo` field.

## Contributor workflow

This guide covers building and contributing to the **StartOS OS product** in `projects/start-os/` — the `startbox` / `start-container` bins, the web UIs, the container runtime, and the bootable OS image. It is the source of truth for the OS-image toolchain and the build/deploy targets.

Start from the root [AGENTS.md](../../AGENTS.md) for the shared toolchain (Rust, Node 24, Docker, Make, git), branch policy, and the repo-wide commit/PR conventions; this section adds the StartOS-specific setup on top.

If you want to **package a service** for StartOS instead, see the [packaging guide](https://docs.start9.com/packaging).

### Documentation

The end-user book lives under `docs/` and is served at `/start-os/`. This product's repo docs: [README.md](README.md) (what it is / usage), [ARCHITECTURE.md](ARCHITECTURE.md) (how it's wired), [AGENTS.md](AGENTS.md) (agent rules and contributor workflow; `CLAUDE.md` is a one-line `@AGENTS.md` import).

### Prerequisites

The OS product is a thin wrapper over the shared `start-core` crate (`shared-libs/crates/start-core`), the shared TypeScript modules (`shared-libs/ts-modules`), and the SDK (`projects/start-sdk`). Build commands run from the **repo root** unless noted; the product dir is `projects/start-os`.

If you're only working on the admin UI or setup-wizard, you don't need the OS-image toolchain below — the web apps build and run standalone against mock data. See [`shared-libs/ts-modules/AGENTS.md`](../../shared-libs/ts-modules/AGENTS.md).

Beyond the shared toolchain in the [root AGENTS](../../AGENTS.md#environment-setup), **building the OS image needs multi-arch emulation and image-packaging tools** (Debian/Ubuntu):

```sh
sudo apt install -y qemu-user-static binfmt-support squashfs-tools b3sum

# Register cross-arch binfmt handlers and a buildx builder (one-time; safe to re-run)
docker run --privileged --rm tonistiigi/binfmt --install all
docker buildx create --name start9 --use 2>/dev/null || docker buildx use start9
```

#### Development Mode

For faster iteration during development:

```sh
. ./devmode.sh
```

This sets `ENVIRONMENT=dev` and `GIT_BRANCH_AS_HASH=1` to prevent rebuilds on every commit.

### Build configuration

OS builds use the repo-wide build variables (`PLATFORM`, `ENVIRONMENT`, `PROFILE`, `GIT_BRANCH_AS_HASH` — see the [root AGENTS](../../AGENTS.md#build-configuration)). The OS-specific values:

**`PLATFORM`:** `x86_64`, `x86_64-nonfree`, `x86_64-nvidia`, `aarch64`, `aarch64-nonfree`, `aarch64-nvidia`, `riscv64`, `riscv64-nonfree`, `rockchip64`, `raspberrypi`.

- `-nonfree` variants include proprietary firmware and drivers
- `-nvidia` variants add NVIDIA drivers
- `raspberrypi` includes non-free components by necessity
- Platform is remembered between builds if not specified

**`ENVIRONMENT` flags:**

- `dev` — enables password SSH before setup, skips frontend compression
- `unstable` — enables assertions and debugging with a performance penalty
- `console` — enables tokio-console for async debugging

### Building

The web UIs are embedded into `startbox` at compile time (`include_dir!`), so the web build must precede the Rust build — always go through the `Makefile`, which encodes the ordering. For faster web iteration use `npm run start:ui` (see [`shared-libs/ts-modules/AGENTS.md`](../../shared-libs/ts-modules/AGENTS.md)).

```sh
make start-os-uis              # build both embedded UIs first
cargo check -p start-os        # verify the OS bins compile (startbox, start-container)
make start-os-ui                # build the admin UI (start-os-uis for ui + setup-wizard)
make start-os                   # build all OS artifacts (bins + web + container-runtime image)
make start-os-$(IMAGE_TYPE)     # build the bootable image (start-os-iso; start-os-img on Raspberry Pi)
make start-os-deb               # Debian package (start-os-squashfs for the squashfs image)
```

`make start-core-ts-bindings` regenerates the TS bindings from the Rust types (see [Cross-layer changes](#cross-layer-changes)).

#### Kernel backport packages

Before changing or retiring the signed-kernel bridge, read
[`build/image-recipe/kernel-backports/AGENTS.md`](build/image-recipe/kernel-backports/AGENTS.md).
That directory owns its build rules, tests, configuration and removal boundary.

#### Deploying to a device

These targets push to a **live device** and are slow/destructive — be deliberate. For devices on the same network:

| Target                                        | Description                                     |
| --------------------------------------------- | ----------------------------------------------- |
| `start-os-update-startbox REMOTE=start9@<ip>` | Deploy binary + UI only (fastest)               |
| `start-os-update-deb REMOTE=start9@<ip>`      | Deploy full Debian package                      |
| `start-os-update REMOTE=start9@<ip>`          | OTA-style update                                |
| `start-os-emulate-reflash REMOTE=start9@<ip>` | Reflash as if using a live ISO                  |
| `start-os-update-overlay REMOTE=start9@<ip>`  | Deploy to in-memory overlay (reverts on reboot) |

To deploy a **CI build** rather than a local one — no local compile, and the image is exactly what alpha testers get:

| Target                                                         | Description                                     |
| -------------------------------------------------------------- | ----------------------------------------------- |
| `start-os-update-from-gha REMOTE=start9@<ip>`                  | Latest successful master build                  |
| `start-os-update-from-gha REMOTE=start9@<ip> RUN_ID=<id\|url>` | A specific Actions run (e.g. an integration PR) |
| `start-os-update-from-gha REMOTE=start9@<ip> BRANCH=<name>`    | That branch's latest successful build           |

It reads the platform off the device, downloads that run's `startos-*_<platform>.squashfs`, and runs the same checksummed upgrade as `start-os-update-squashfs`. Needs `gh` (authenticated), `b3sum`, and `jq`. Squashfs artifacts expire 14 days after the run. `scripts/update-from-gha.sh --help` documents the rest.

For devices on a different network (uses [magic-wormhole](https://github.com/magic-wormhole/magic-wormhole)):

| Target                       | Description              |
| ---------------------------- | ------------------------ |
| `start-os-wormhole`          | Send the startbox binary |
| `start-os-wormhole-deb`      | Send the Debian package  |
| `start-os-wormhole-squashfs` | Send the squashfs image  |

#### Creating a VM

Install virt-manager:

```sh
sudo apt install -y virt-manager
sudo usermod -aG libvirt $USER
sudo su $USER
virt-manager
```

Build an ISO first:

```sh
PLATFORM=$(uname -m) ENVIRONMENT=dev make start-os-iso
```

Then follow the screenshot walkthrough in [`assets/create-vm/`](assets/create-vm/) to create a new virtual machine. Key steps:

1. Create a new virtual machine
2. Browse for the ISO — create a storage pool pointing to your `results/` directory
3. Select "Generic or unknown OS"
4. Set memory and CPUs
5. Create a disk and name the VM

### Testing

```sh
make test                      # Rust + SDK + container-runtime + shell
make start-core-test                 # backend only
make backup-fs-test                  # backup-fs library tests except the /dev/fuse suite
make start-os-scripts-test           # shell scripts under build/lib/scripts (suite in build/tests/)
```

The privileged subcontainer exec regression suite runs inside a disposable Linux VM:

```sh
sudo bash projects/start-os/build/tests/subcontainer-exec-test.sh /path/to/start-container /path/to/static-busybox
```

It exercises concurrent execs, rootfs isolation, read-only roots, user/workdir/environment settings,
nested user namespaces, and command exit codes. It requires root and a statically linked BusyBox.
The launch teardown regression uses the same fixtures in a private mount namespace.
Install the tested binary at `/usr/bin/start-container` in the disposable VM; the launcher executes that path:

```sh
sudo unshare --mount --propagation private bash projects/start-os/build/tests/subcontainer-launch-test.sh /usr/bin/start-container /path/to/static-busybox
```

It checks that killing the launch parent kills the image init and its descendants, as root and a numeric user.
Commandless init cases cover early and ready launcher death, graceful shutdown, and both pipe and PTY launches.
The end-to-end attach suite runs on a StartOS VM with an installed package whose selected
subcontainer is running and provides `sh`:

```sh
bash projects/start-os/build/tests/package-attach-test.sh /usr/bin/start-cli <package-id> <subcontainer-name>
```

The container-runtime has its own test suite — see [container-runtime/AGENTS.md](container-runtime/AGENTS.md). Note CI builds a multi-platform matrix (apple-darwin + aarch64/x86_64/riscv64 musl); local `cargo check` is linux-only, so consider platform-specific impact.

### Formatting

```sh
make start-os-format            # format this product's Rust (core bins + backup-fs)
make start-os-format-check      # CI-style check
make web-format                 # prettier (root config) — covers web + container-runtime
```

### Cross-layer changes

Follow the root cross-layer verification order. Backend-only checks target
`cargo check -p start-core`; building `startbox` also requires both embedded UIs.
