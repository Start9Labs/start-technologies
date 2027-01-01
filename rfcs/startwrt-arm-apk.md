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
all — verified absent from `mvebu/cortexa53` in the 25.12.5 tree).
Shipping per-board StartWRT images would mean adopting upstream's
thousands-of-images cost model for hardware we don't control.

The ecosystem's intended path for third-party software is a **package**: the
user (or an Image Builder run) brings the board support via upstream's own
image; StartWRT arrives as an `apk`, with dependencies (kmods included)
resolved against the user's release feeds. Every board upstream supports is
covered on day one, and installing a newer package replaces registry OTA as
the update channel.

A bare binary is not the unit that works: the image build stages a payload
beyond the binary (`projects/start-wrt/build/stage-files.sh` — procd init, a
smartdns init replacement, five hotplug scripts, `nftables.d` snippets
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
  aws-lc-sys/ring — and the builder image lacks the Rust target); x86_64
  followed the launch as one more row (triple already in the builder image).
- **apk only, OpenWrt 25.12 minimum** (matches our pinned upstream release).
  No opkg/24.10 support.
- **Opt-in takeover.** Installing starts StartWRT in guest mode; an idempotent
  `adopt` step, confirmed from a UI screen or `startwrt-cli adopt`, hands the
  router over.

## Design

### Arch table

One table drives binaries, CI, and package fan-out; each row is
`{OpenWrt package arch → Rust triple}`. OpenWrt package architectures are the
per-target CPU tunings, and the aarch64 space enumerated from the pinned
25.12.6 tree is exactly four:

| package arch                  | Rust triple                      | launch                  |
| ----------------------------- | -------------------------------- | ----------------------- |
| `aarch64_cortex-a53`          | `aarch64-unknown-linux-musl`     | yes (Flint 2 / filogic) |
| `aarch64_cortex-a72`          | `aarch64-unknown-linux-musl`     | yes                     |
| `aarch64_cortex-a76`          | `aarch64-unknown-linux-musl`     | yes                     |
| `aarch64_generic`             | `aarch64-unknown-linux-musl`     | yes                     |
| `arm_cortex-a15_neon-vfpv4` … | `armv7-unknown-linux-musleabihf` | later (spike-gated)     |
| `x86_64`                      | `x86_64-unknown-linux-musl`      | after launch            |

The binary is a static baseline build, so all rows sharing a triple share one
payload, packaged once per row under that row's label. apk installs a package
only where `/etc/apk/arch` names its label, which is the refusal a pre-install
script cannot give (apk ignores its exit status): the aarch64 packages install
on no other architecture, the riscv64 K1 firmware image included. A package for
the K1's own architecture would install over the firmware's files, so the image
has to own them in apk's database before one is built. When armv7 lands, pre-v7 arches (`arm_arm926ej-s`, xscale, …) are
deliberately excluded — the baseline binary cannot run there.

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
SDK) that installs:

- `/usr/bin/startwrt` + the `startwrt-ctrld`/`startwrt-cli` symlinks;
- `/etc/init.d/startwrt` (procd), `/etc/init.d/startwrt-migrate` and
  `/etc/init.d/startwrt-dnsinject`;
- `/etc/init.d/startwrt-smartdns` — **our own service name**. The image build
  overwrites `/etc/init.d/smartdns` in place, but a package cannot own another
  package's file (apk conflicts). Migration of the running service is
  `adopt`'s job (below); the daemon's smartdns restarts target the new name.
- hotplug scripts (`/etc/hotplug.d/iface/99-startwrt-*`); fw4 includes, staged
  under `/usr/share/startwrt/nftables.d` and linked into
  `/usr/share/nftables.d` by adopt (a stock sysupgrade removes both with the
  package); `keep.d/startwrt`, whose paths the postinst also lists in
  `/etc/sysupgrade.conf`, which outlives the package;
- an apk commit hook (`/lib/apk/commit_hooks.d/startwrt`) and the shell
  helpers it shares with the removal script
  (`/usr/share/startwrt/packages.sh`). apk writes its database and world once
  a whole transaction is done, so only a hook that runs then can tell which
  dependencies arrived with StartWRT: it stops and disables the services only
  those dependencies need (dbus, avahi-daemon, nlbwmon) until adoption starts
  them, and records their config files as absent from the stock snapshot;
- `config install 'install'` in `/etc/config/startwrt`, `mode = apk`, stamped
  by the preinst before the daemon first starts. In UCI rather than a state
  file because sysupgrade preserves `/etc/config` unconditionally.

Runtime `Depends:` audited out of `build/openwrt.diffconfig`, separating what
the daemon needs at runtime (smartdns, `kmod-nft-socket`, kmod-wireguard,
wireguard-tools, conntrack, avahi-dbus-daemon, …) from image niceties
(i2c-tools, mt76 kmods, etc.). kmods resolve from the user's own release
feeds, so they always match the running kernel.

### `adopt` — the opt-in (guest mode by default)

The postinst does **not** adopt. It runs `startwrt-cli prepare` — the uhttpd
and LuCI changes alone, so the daemon can own :80 and :443 — and starts the daemon in guest
mode: the opt-in screen on `http://router.lan/` (a dnsmasq `host-record=` plus a
DHCP option 114 announcement — deliberately not the wildcard captive hijack,
which would break a working router's DNS), every other Host proxied to LuCI
unchanged, and none of the boot reconcilers. `adopt.status` is a dry run;
`adopt.apply` is the confirmation, and leaves guest mode without a daemon
restart. Conflicts with the router's config are enumerated (found /
requirement / remedy) and replaced only with `resolveConflicts`; remedies are
netmask-to-/24 keeping the address, readdress to 192.168.0.1/24 (DHCP,
missing or public LAN address), rename the single candidate interface to
`lan` with firewall/dhcp/wireless references carried, bridge a bare-port LAN
as `br-lan`, create a default dnsmasq or keep the first of several, create a
missing LAN pool, re-enable a disabled LAN pool or DNS listener, and rename the
WAN's firewall zone to `wan` with the rules that name it. A first adopt needs a
root password, which is StartWRT's login: the web flow creates one before
login, and `startwrt-cli adopt` asks for one on a terminal. Setting
`startwrt.install.auto_adopt=1` before install (after `touch
/etc/config/startwrt` and `uci set startwrt.install=install`) restores the
unattended takeover for that one install; a conflict or a missing root password
leaves it in guest mode. On an already-adopted router the postinst runs `startwrt-cli adopt`
as a repair and never leaves the router un-adopted. An enabled miniupnpd is a
conflict too (StartWRT's port control uses its ports); its remedy disables it.

`startwrt-cli adopt` is idempotent. Its responsibilities:

1. Assert StartWRT's requirements — **adapting, not transplanting**. The
   daemon never reads `dropbear`, `luci`, `nlbwmon`, `rpcd` or `uhttpd`, and
   reads `system` only for `@system[0].{zonename,hostname}`, so **no config
   file is taken wholesale**. Adopt asserts a compiled-in set
   (`backend/ctrl/src/adopt/assert.rs`): the `lan` interface name (a missing
   `wan` or `wan6` is a warning) and a real ULA in `network`; one main dnsmasq
   and a `dhcp` section named `lan` in `dhcp`; a `wan` zone and LAN zone membership in `firewall`; LuCI's
   move to loopback :8080 in `uhttpd`; persistent daily archives in
   `nlbwmon`. The router's own LAN address, hostname, timezone, firewall
   rules, DHCP pool, SSH and LuCI settings survive untouched, and so does the
   operator's session, unless the user accepts a listed conflict remedy. A
   conflict is never resolved without that confirmation, and one with no
   remedy (two LAN candidates) blocks. `--dry-run` previews the whole set.
2. Migrate DNS: stop + disable stock `smartdns`, enable `startwrt-smartdns`.
3. Run the boot reconcilers the daemon skipped in guest mode, which include
   keeping `router.lan` pointed at the LAN address.

The assertions run on **every** adopt, not just the first, which is what makes
reinstall-after-sysupgrade safe: sysupgrade keeps `/etc/config` and strips
packages, so the reinstall finds the adopted configuration in place, re-asserts
the requirements against it and links the firewall includes again.
`first_adopt` gates what happens once: the root-password requirement, the
stock-config snapshot (saved at install, brought up to date at the first
adopt), the IPv6 seeds (`ip6assign 60`, RA and DHCPv6 on the LAN), which the
user may legitimately turn off later, the conflicts over the user's own
settings, marking every migration applied (or applying the pending ones where
a removed install left its record), and recording the opt-in, which comes
last.

### Daemon changes

- **Image detection.** Registry OTA, setup mode and the eMMC installer apply
  only to firmware with the serial setup console baked into its read-only
  rootfs (`/rom/usr/sbin/startwrt-serial`). Both the staged and package-built
  images provide it; a stock sideload does not.
- **SmartDNS service name.** Firmware images and stock sideloads use
  `/etc/init.d/startwrt-smartdns`.

### Feed + publishing

Descoped for now (2026-08-19): no feed infrastructure, no CI matrix, no
publishing pipeline in this iteration. Testing and dev iteration use
**sideloading** — `apk` installs from a local file (`apk add --allow-untrusted
/tmp/startwrt-*.apk`; dependencies still resolve from the router's configured
upstream feeds), so the whole bench flow needs no feed.

Decided 2026-12-01: publishing starts with sideloading. Each StartWRT release
carries the four aarch64 packages as downloads on its GitHub release, and the
book tells the user to take the one `/etc/apk/arch` names. Building them in CI
and attaching them from `manage-release.sh` is the first publishing step. The
later step: an apk feed signed with a Start9 key served from S3/CDN,
mirroring the existing channel pattern (CI → beta feed with the CI key;
production promotion via `manage-release.sh`), plus the `compile` job in
`.github/workflows/start-wrt.yaml` becoming an arch matrix — with the
coupled-changes rules honored (workflow `paths:` ↔ `build.mk`; workflow
publish constants ↔ `manage-release.sh`).

Decided 2026-12-21: the signed feed follows that channel pattern. CI's
release dispatch signs each build's packages with a CI key into
`apk/beta/` of the StartWRT bucket; `manage-release.sh feed` signs the
release's packages with the production key into `apk/stable/`. Each
architecture has its own directory and `packages.adb`, and every package
installs the production public key in `/etc/apk/keys` and its architecture's
stable index in `/lib/apk/repositories.d`, so `apk upgrade` updates a router.
A same-named list in `/etc/apk/repositories.d` selects an operator's feed
across upgrades. No package trusts the CI key: a beta tester adds it.
Packages from CI carry the run number as their release (`1.6.0-r<run>`),
so a rebuilt version upgrades its predecessor.

Decided 2026-12-23: the feed keys are the P-521 signing subkeys of
Start9's apt keys, `apt/start9.gpg` for the stable feed and
`apt/start9-alpha.gpg` for the beta one, and routers reach the feed under a
Start9 hostname, `wrt.packages.start9.com`, rather than the CDN's.

### Docs + changelog

New user-docs chapter: supported architectures, install/adopt semantics
(guest mode and the opt-in), sysupgrade caveat
(config survives, reinstall the apk after upstream sysupgrade), 25.12+/apk-only
support statement. A changelog fragment under the prospective version (tags fetched
fresh at landing time, per repo rules).

## Non-goals

- Guided remediation beyond the compiled-in remedies (e.g. choosing between
  two LAN candidates), `startwrt-cli unadopt`, dumb-AP deployments, non-/24
  LANs, `ddns` `wan`-section ownership, a non-standard SSH port.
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
  the opt-in screen and adopt work over ethernet; core flows bench-pass
  (DHCP/DNS/devices, WireGuard, remote access, port-control/SNI); config
  survives a stock sysupgrade + apk reinstall.
- **M3 — shipping (deferred):** feed publishing pipeline + CI matrix +
  release integration. Stretch: QEMU armsr/armv8 `apk add` smoke test in CI.
