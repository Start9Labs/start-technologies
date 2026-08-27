# StartWRT: ARM Builds via APK on Stock OpenWrt

Status: accepted for implementation (scoped 2026-08-19). Owner: unassigned.

StartWRT today ships one way: a full flashable OpenWrt image for the SpaceMiT K1
(riscv64). This RFC adds a second delivery mode — **StartWRT as an installable
`apk` package on a user's own stock upstream OpenWrt** — launching for armv8
(aarch64) with the arch plumbing designed so armv7 and x86_64 are later
additions of table rows, not new machinery. The K1 image pipeline is untouched.

## Background

### Why a package, not ARM images

OpenWrt's wide ARM hardware support lives in per-SoC targets with one image per
device profile — there is no universal ARM image. The generic alternative,
`armsr`, requires UEFI/EBBR firmware that typical router hardware lacks (and the
one bench device considered first, the Netgate 2100, has no upstream support at
all — verified absent from `mvebu/cortexa53` in the pinned 25.12.5 tree).
Shipping per-board StartWRT images would mean adopting upstream's
thousands-of-images cost model for hardware we don't control.

The ecosystem's intended path for third-party software is a **package**: the
user (or an Image Builder run) brings the board support via upstream's own
image; StartWRT arrives as an `apk` from a Start9 feed, with dependencies
(kmods included) resolved against the user's release feeds. Every board
upstream supports is covered on day one, and `apk upgrade` replaces registry
OTA as the update channel.

A bare binary is not the unit that works: the image build stages a payload
beyond the binary (`projects/start-wrt/build/stage-files.sh` — procd init, a
smartdns init replacement, four hotplug scripts, `nftables.d` snippets
including one that hard-requires `kmod-nft-socket`, sysupgrade `keep.d`), and
anything hand-copied to `/usr/bin` on a squashfs image dies at the next
sysupgrade. The package owns all of it and declares the dependencies.

### Reference/bench device

GL.iNet Flint 2 (GL-MT6000): MT7986A, 4× Cortex-A53 (armv8), 1GB RAM, 8GB
eMMC, `mediatek/filogic` target (`glinet_gl-mt6000` profile verified in the
pinned tree), Wi-Fi on the same mt76 driver family as the K1's card. FCC
authorization Dec 2023 — grandfathered under the March 2026 FCC foreign-router
rules, whose grandfathering covers continued sale and import with no sunset
(the March 2027 firmware-update floor was extended to ≥ Jan 1 2029 and governs
the manufacturer's update path, not ours). Flashed over Ethernet (stock
OpenWrt-based UI accepts a vanilla sysupgrade image; U-Boot recovery web server
as the unbrick path).

### Decisions already made

- **armv8-only launch.** armv7 waits on a spike (32-bit musl C-deps —
  aws-lc-sys/ring — and the builder image lacks the Rust target); x86_64 is a
  future one-row addition (triple already in the builder image).
- **apk only, OpenWrt 25.12 minimum** (matches our pinned upstream release).
  No opkg/24.10 support.
- **Full takeover at install** ("installing this hands your router to
  StartWRT"), applied by an idempotent `adopt` step. The deferred guest-mode
  feature later moves the _trigger_ of that same step from postinst to an
  opt-in UI screen; nothing else changes.

## Design

### Arch table

One table drives binaries, CI, and package fan-out; each row is
`{OpenWrt package arch → Rust triple}`. OpenWrt package architectures are the
per-target CPU tunings, and the aarch64 space enumerated from the pinned
25.12.5 tree is exactly four:

| package arch                  | Rust triple                      | launch                  |
| ----------------------------- | -------------------------------- | ----------------------- |
| `aarch64_cortex-a53`          | `aarch64-unknown-linux-musl`     | yes (Flint 2 / filogic) |
| `aarch64_cortex-a72`          | `aarch64-unknown-linux-musl`     | yes                     |
| `aarch64_cortex-a76`          | `aarch64-unknown-linux-musl`     | yes                     |
| `aarch64_generic`             | `aarch64-unknown-linux-musl`     | yes                     |
| `arm_cortex-a15_neon-vfpv4` … | `armv7-unknown-linux-musleabihf` | later (spike-gated)     |
| `x86_64`                      | `x86_64-unknown-linux-musl`      | later                   |

The binary is a static baseline build, so all rows sharing a triple share one
payload; fan-out is package metadata only. When armv7 lands, pre-v7 arches
(`arm_arm926ej-s`, xscale, …) are deliberately excluded — the baseline binary
cannot run there.

**Cross-build:** the existing dockerized `cargo-zigbuild` flow.
`start9/cargo-zigbuild` already has `aarch64-unknown-linux-musl` +
`/opt/sysroot/aarch64` (StartOS precedent). All K1-specific handling in
`build/build-rust.sh` (RVA23 override, zigcc wrappers, `verify-isa.sh`) is
gated on `riscv64gc` and stays; aarch64 needs no special flags.
`build/builder-alias.sh` hardcodes the riscv env-var names and must derive
them from the triple. `build.mk` grows per-arch binary targets from the table;
bare `make start-wrt` still means the K1. The web dist is arch-independent.

### The package

New `projects/start-wrt/package/`: an OpenWrt package (built via the upstream
SDK for `aarch64_cortex-a53` first) that installs:

- `/usr/bin/startwrt` + the `startwrt-ctrld`/`startwrt-cli` symlinks;
- `/etc/init.d/startwrt` (procd);
- `/etc/init.d/startwrt-smartdns` — **our own service name**. The image build
  overwrites `/etc/init.d/smartdns` in place, but a package cannot own another
  package's file (apk conflicts). Migration of the running service is
  `adopt`'s job (below); the daemon's smartdns restarts target the new name.
- hotplug scripts (`/etc/hotplug.d/iface/99-startwrt-*`), nftables snippets
  (`/etc/nftables.d/*.nft`), `keep.d/startwrt`;
- the `firstboot_config` UCI defaults, staged for `adopt` (not blindly copied
  over `/etc/config`);
- `config install 'install'` in `/etc/config/startwrt`, `mode = apk` (postinst).
  In UCI rather than a state file because sysupgrade preserves `/etc/config`
  unconditionally.

Runtime `Depends:` audited out of `build/openwrt.diffconfig`, separating what
the daemon needs at runtime (smartdns, `kmod-nft-socket`, kmod-wireguard,
wireguard-tools, conntrack, avahi-dbus-daemon, …) from image niceties
(i2c-tools, mt76 kmods, etc.). kmods resolve from the user's own release
feeds, so they always match the running kernel.

### `adopt` — takeover at install

`startwrt-cli adopt`, idempotent, invoked by postinst (later by the guest-mode
opt-in). Responsibilities:

1. Assert StartWRT's requirements — **adapting, not transplanting**. The audit
   is done, and it resolved further toward "adapt" than this RFC first
   assumed: the daemon never reads `dropbear`, `luci`, `nlbwmon`, `rpcd` or
   `uhttpd`, and reads `system` only for `@system[0].{zonename,hostname}`, so
   **no config file is taken wholesale**. Adopt asserts a compiled-in set
   (`backend/ctrl/src/adopt/assert.rs`): the `lan`/`wan`/`wan6` interface names
   and a real ULA in `network`; one main dnsmasq and a `dhcp` section named
   `lan` in `dhcp`; a `wan` zone and LAN zone membership in `firewall`; LuCI's
   move to :8080 in `uhttpd`; persistent daily archives in `nlbwmon`. The
   router's own LAN address, hostname, timezone, firewall rules, DHCP pool,
   SSH and LuCI settings survive untouched — so does the operator's session,
   since the LAN is not readdressed. A requirement adopt cannot satisfy (no
   `lan` interface, a non-RFC1918 or non-/24 or DHCP-addressed LAN, two main
   dnsmasq instances) is a refusal that writes nothing and names the remedy,
   never a guess. `--dry-run` previews the whole set.
2. Migrate DNS: stop + disable stock `smartdns`, write our generated config,
   enable `startwrt-smartdns`.
3. Enable + start the `startwrt` service.

The assertions run on **every** adopt, not just the first, which is what makes
reinstall-after-sysupgrade safe: sysupgrade keeps `/etc/config` and strips
packages, so the reinstall finds the router's _stock_ dhcp and firewall back in
place and has to re-assert the requirements against them. `first_adopt` gates
only the stock-config snapshot and the IPv6 posture seed, which the user may
legitimately turn off later.

### Daemon changes

- **Install-mode awareness.** `update.rs`/`system.rs` currently resolve
  registry OTA assets by platform (`/tmp/sysinfo/board_name` via
  `registry/device_info.rs`). With `install-mode = apk`, the update surface
  reports "updates come from your package feed" instead of failing platform
  lookups; absence of the marker means image mode (fielded K1s unchanged).
- **K1-path gating.** EEPROM Wi-Fi provisioning already degrades to a logged
  error (`bins/daemon.rs:254`); the eMMC installer (`flash.rs`) and serial
  dispatcher expectations get platform-gated so ARM installs neither log noise
  nor offer impossible actions.
- **smartdns service name** resolved per install mode (or unified later; the
  K1 image may converge on the owned-name mechanism as follow-up cleanup).

### Feed + publishing — deferred

Descoped for now (2026-08-19): no feed infrastructure, no CI matrix, no
publishing pipeline in this iteration. Testing and dev iteration use
**sideloading** — `apk` installs from a local file (`apk add --allow-untrusted
/tmp/startwrt-*.apk`; dependencies still resolve from the router's configured
upstream feeds), so the whole bench flow needs no feed. When publishing is
picked back up: an apk feed signed with a Start9 key served from S3/CDN,
mirroring the existing channel pattern (CI → beta feed with the CI key;
production promotion via `manage-release.sh`), plus the `compile` job in
`.github/workflows/start-wrt.yaml` becoming an arch matrix — with the
coupled-changes rules honored (workflow `paths:` ↔ `build.mk`; workflow
publish constants ↔ `manage-release.sh`).

### Docs + changelog

New user-docs chapter: supported architectures, adding the feed + key,
install/adopt semantics (explicit takeover statement), sysupgrade caveat
(config survives, reinstall the apk after upstream sysupgrade), 25.12+/apk-only
support statement. CHANGELOG entry under the prospective version (tags fetched
fresh at landing time, per repo rules).

## Non-goals

- Guest-mode opt-in UI / config reconciliation (explicitly deferred; `adopt`
  is designed as its future backend).
- ARM flashable images (per-board or armsr). Related but unblocking: patch
  `openwrt-patches/0003` (crc32c rename) is unconditional and would break any
  6.12-kernel target if we ever do build one — worth making
  kernel-version-conditional as unrelated cleanup.
- opkg/OpenWrt ≤ 24.10 support; Netgate 2100; any K1 behavior change.

## Milestones

- **M0 — spikes:** aarch64 `cargo zigbuild` of `startwrt`; hello-world apk
  built with the filogic SDK installed on the Flint 2 (validates toolchain,
  SDK, feed mechanics before real work).
- **M1 — binaries:** arch table in `build.mk`, generalized build scripts.
- **M2 — the feature:** the apk **sideloads** onto a stock upstream Flint 2;
  adopt brings up the Wi-Fi AP + wizard over ethernet; core flows bench-pass
  (DHCP/DNS/devices, WireGuard, remote access, port-control/SNI); config
  survives a stock sysupgrade + apk reinstall.
- **M3 — shipping (deferred):** feed publishing pipeline + CI matrix +
  release integration. Stretch: QEMU armsr/armv8 `apk add` smoke test in CI.
