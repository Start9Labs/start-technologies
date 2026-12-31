# AGENTS.md

Operating rules for **StartWRT** — Start's OpenWrt-based router OS. This scope assumes
you've read the root [`AGENTS.md`](../../AGENTS.md); only start-wrt-specific rules live here.

StartWRT pairs a Rust backend (single `startwrt` binary: RPC daemon + CLI) with an Angular UI
(a project in the root Angular workspace) embedded into that binary, shipped as a flashable
OpenWrt image for the SpaceMiT K1 (BananaPi-F3) and as an apk package for stock aarch64 and
x86_64 OpenWrt. See [ARCHITECTURE.md](ARCHITECTURE.md) and [API_CONTRACT.md](API_CONTRACT.md) (the RPC contract).

## Monorepo integration (read this first)

start-wrt was migrated from its own repo into this monorepo. Key consequences:

- **Backend crates are members of the root Cargo workspace** (`projects/start-wrt/backend/{ctrl,uciedit,uciedit_macros}`), not a separate workspace. The binary therefore lands in the **workspace-root `target/`**, not `backend/target/`. Build with `cargo build -p startwrt-core --bin startwrt` from the repo root.
- **`startwrt-core` consumes shared code directly:** the old embedded `start-os` submodule is gone — its `core/` crate is now the shared `start-core`, pulled in **aliased** as `startos` (`startos = { package = "start-core", path = "../../../../shared-libs/crates/start-core" }`) so existing `use startos::…` imports resolve unchanged. `rpc-toolkit` and `imbl-value` likewise point at the vendored `shared-libs/crates/` copies, not git/crates.io.
- **The web is a project in the root Angular workspace** (`start-wrt` in the root `angular.json`), sharing the root `package.json`/`node_modules`/`tsconfig.json` like every other app. Build it with `npm run build:wrt`, serve with `npm run start:wrt`, type-check with `npm run check:wrt` (all run from the repo root). It adopts `@start9labs/shared` for its common utilities — see [`web/AGENTS.md`](web/AGENTS.md).
- **`openwrt/` is a disposable, gitignored build workspace** (no submodule, no fork, no git repo inside). `make start-wrt-openwrt-setup` rebuilds it from the sha256-pinned upstream release tarball ([`build/openwrt-version`](build/openwrt-version)) and applies the Start9 delta: [`openwrt-patches/`](openwrt-patches/) (modified upstream files, applied with `patch -p1`) + [`openwrt-overlay/`](openwrt-overlay/) (added files, rsynced over the tree), plus the StartWRT package from [`package/startwrt/`](package/startwrt/). Every setup run **rebuilds the tree** (generated state — `dl/`, `build_dir/`, `feeds/`, `.config`, keys — is preserved) — never keep work inside it; change the patch/overlay dirs instead (workflow in [AGENTS.md](AGENTS.md#openwrt-tree-pinned-upstream--patches--overlay)). The binary build does _not_ need the workspace, only the full image does.
- **Build targets live in [`build.mk`](build.mk)** (included by the root `Makefile`), not a standalone product Makefile. From the repo root: `make start-wrt` (binary+web), `make start-wrt-image` (full image), `make start-wrt-update STARTWRT_REMOTE=…` (deploy). When you change a build input in `build.mk`, mirror it into StartWRT's entry in `.github/scripts/changed-products.mjs` (root AGENTS.md "Coupled changes").

## Operating rules

- **Pick the deploy by what changed.** `make start-wrt-update` replaces the binary alone and assumes the router already has every service script, include and dependency the binary needs. `make start-wrt-update-apk` installs the `startwrt` package on stock aarch64 or x86_64 OpenWrt or on a K1 already booted from a package-built image. Use it for `startwrt` files and dependencies, even for a rebuild at the same version. Use a firmware upgrade (`make start-wrt-image`, then sysupgrade with settings kept) to move a staged image to package-built firmware or to change `startwrt-image`, including the set of firewall include links, the diffconfig or the OpenWrt delta.
- Don't run `make start-wrt-image` (full OpenWrt build) unsolicited — it fetches the OpenWrt tree and takes hours. For backend work use `cargo build -p startwrt-core --bin startwrt`; for frontend work use `npm run start:wrt`. Use `make start-wrt-update STARTWRT_REMOTE=…` only when explicitly asked to deploy — a request to test on the [live bench](#live-bench) is that request, for the bench router alone.
- Read the component-level `AGENTS.md` before operating on that component — they document footguns specific to each tree.
- **Two install modes.** A Start9 firmware image is detected, never stamped: `adopt::is_image_install()` requires the serial setup console in the read-only rootfs (`/rom/usr/sbin/startwrt-serial`). Every firmware image carries it, including on the virtual bench. Registry OTA, setup mode and flashing (`/api/setup/flash` and `setup.flash`) key on that alone — never on config, which a sysupgrade or a restore carries across. A package install is stamped `config install 'install'` / `mode apk` in `/etc/config/startwrt` by the apk **preinst**; the prerm, the postrm and the apk commit hook act on a stamped router alone. apk ignores a pre-install script's exit status, so a script cannot refuse an install; the package's architecture label does. `build.mk` builds one package per OpenWrt package architecture in `STARTWRT_APK_ARCHES`, each carrying the binary of its Rust architecture (`startwrt_apk_rust_arch`), and apk installs a package only where `/etc/apk/arch` names its label. Those packages are published to Start9's signed apk feed (`STARTWRT_FEED_URL`): each installs the feed's production public key, which the build derives from `STARTWRT_FEED_KEYRING`, in `/etc/apk/keys` and its architecture's default index in `/lib/apk/repositories.d/startwrt.list`. An operator's same-named list under `/etc` takes precedence and survives package upgrades. The K1 image and its deploy package carry neither the key nor the default list. Settings offers a package install the feed's updates (`backend/ctrl/src/update/package.rs`): `system.newer-versions` queries the effective list (an operator's `/etc` list, else the default) without refreshing apk's shared cache. `system.update` requires one replacement candidate in its apk cache: the package that matches the confirmed version from that feed. It refuses a file-install checksum pin in apk’s world before starting the update; the install guide's first step replaces that pin. apk enforces the router's other world constraints. The detached worker logs to `/run/startwrt/upgrade.log` and holds update admission through the daemon restart and cache cleanup. The daemon the upgrade starts logs the outcome. `build/apk-feed.sh` alone lays out a feed, signing each architecture's index over one build's packages, and CI numbers each build's package release (`STARTWRT_PKG_RELEASE`), so a rebuilt version upgrades the one before it. The `riscv64_generic` package `start-wrt-update-apk` builds for K1 firmware is never published. The package scripts recognise firmware by the same file and leave it managed: no stamp, no guest preparation, and the postinst restarts the daemon and reloads the firewall. `adopted` records the opt-in; only removing the package (`apk del`, whose prerm a sysupgrade never runs) clears it. **A package install starts in guest mode** (`adopt::awaits_adoption()`: not a firmware image, the package installed — apk's `/lib/apk/packages/startwrt.list` — and not `adopted`; a host that merely runs the binary is neither): the postinst runs `startwrt-cli prepare` (the uhttpd/LuCI assertions only) and the daemon serves the opt-in screen (`web/src/app/routes/adopt/`) on `http://router.lan/`, proxies every other Host to LuCI, refuses every RPC outside `adopt::guest_allows`, and starts neither its boot reconcilers nor port control and DNS injection; the `99-startwrt-guest-portal` hotplug hook (`startwrt-cli guest-portal` on `lan` ifup/ifupdate) and a 30 s retry keep `router.lan` on the LAN address; LuCI stays on plain HTTP until adoption. Anything in `bins/daemon.rs`'s boot path that writes config belongs in `reconcile_at_boot`, which `adopt.apply` runs afterwards as best-effort repairs; the policy an adopted router reports (the Admin profile and its DNS forwarding, with checked firewall and dnsmasq reloads) is established by `adopt::apply` itself before it records adoption, so `startwrt-cli adopt` and `adopt.apply` leave adoption pending on the same failures; on an unadopted router `startwrt-cli` refuses every command the guest RPC gate does not serve (`guest_serves` in `bins/cli.rs`), so a hotplug script that goes through it needs no gate of its own. The package stages its fw4 includes in `/usr/share/startwrt/nftables.d`, and adopt links them into `/usr/share/nftables.d` (`adopt/includes.rs`, which describes each one); migrations wait for adoption, which marks them all applied, or, where a removed install left its record, applies the ones still pending (`migrate::on_adopt`); a package install runs only those `Migration::on_package_installs` admits and marks the rest applied. A package's install scripts start the daemon outside the boot order, so the daemon runs the pending migrations itself before `reconcile_at_boot`, and the preinst stops the old daemon ahead of an upgrade; runners take turns on a lock. apk rewrites its database and world only once a whole transaction is done, so the question "did this dependency arrive with StartWRT" is answered by the package's apk commit hook (`package/startwrt/files/commit-hook`, installed in `/lib/apk/commit_hooks.d`), which apk runs at that point: every fresh install of an unadopted router leaves it a marker, which the hook discards at the start of any later transaction, and it asks `only_startwrt` (`files/packages.sh`, shared with the prerm), true when nothing but StartWRT keeps an installed package. A service that arrived with StartWRT (`effects::HELD`: dbus, avahi-daemon, nlbwmon) is stopped and disabled by the commit hook, which records it in `startwrt.install.held` and discards the counts nlbwmon kept while the transaction ran; until adoption, which starts it and drops the record, the hook stops a recorded service again after any later transaction that started it (an upgrade of its package does), leaves one the user started by hand running (its pre-commit run notes each held service's state), and releases one the user enabled or another package now needs, enabling and starting it as stock OpenWrt would — a new dependency that starts a service joins that list and the hook's `hold` calls; one that installs an `/etc/config` file joins `dependency_configs` and its Rust mirror `adopt::DEPENDENCY_CONFIGS` (a test compares both lists with the scripts), which the hook records as absent in the snapshot's manifest when it arrived, and the prerm deletes when the manifest lists it absent and only StartWRT keeps its package. apk writing `<config>.apk-new` beside the file means the router already had one. Removal puts back, from the install-time snapshot, the uhttpd and LuCI options `assert_luci_proxy` changes — an option either starts changing joins the prerm's `restore` calls and `stock_uhttpd`, which writes OpenWrt's defaults when the snapshot is gone — copies the snapshot's file itself when option order is all that then differs, unlists those two files from an adopted router's snapshot, and `save_stock_configs` saves whatever the manifest does not list, so the next install snapshots them afresh. A SmartDNS configuration the user wrote at `/etc/smartdns/smartdns.conf` is a first-adopt conflict (the daemon generates that file and deletes one it did not write): confirming saves it as `stock-config/smartdns.conf`, and the prerm moves it back. Removal also deletes StartWRT's firewall tables, its Remote Access and schedule-block rules (`startwrt_remote_*`, `sched_*`) and its crontab lines, bringing up radios a Wi-Fi blackout left down, and on an unadopted router `/etc/startwrt`, the CA's certificates and keys, and the directories the preinst recorded creating for them (`stock-config/.created`). On an adopted router (`.adopted` in the snapshot, or `adopted` in UCI) those survive — the snapshot for the documented restore, StartWRT's state, bandwidth archives, identity and CA for a reinstall — and the profile dnsmasq instances lose their SmartDNS upstreams. **Anything adopting changes on a stock router beyond `assert.rs`'s edits is listed in `adopt/effects.rs` and the "What adopt changes" docs section** — a reconciler or daemon service that starts changing something new adds it there in the same change, and one that overrides a setting of the user's own is a first-adopt conflict in `assert.rs` instead. On an adopted router the postinst runs `startwrt-cli adopt` as a repair, which also has dbus read the policies the transaction installed and restarts an enabled avahi-daemon, then reloads fw4 for include bytes replaced behind unchanged links. OpenWrt's `default_postinst` starts the daemon before the package's own postinst runs, so a repair restarts it only when it restarted uhttpd. An adopt interrupted between its writes and its reloads leaves `/var/run/startwrt-adopt.reload`, naming its scope, and the next one reloads every service its scope covers. A refused preflight creates no marker; a failed required reload leaves the marker in place. A guest apply leaves a full one's marker for the next full apply; adoption starts a stopped dbus rather than signalling it, since SIGHUP kills a dbus-daemon still starting. Guest routing rides on `setup.status.guest` because it is needed before login. Anything that must survive a stock `sysupgrade` belongs in UCI (kept automatically) or in `backend/files/lib/upgrade/keep.d/startwrt`, never in a bare file under `/etc/startwrt`; `/var/log/`, which is tmpfs on stock OpenWrt, is in `startwrt-image`'s list alone. The package's postinst copies its list into `/etc/sysupgrade.conf`, since a sysupgrade removes the package's own copy, recording the lines it added in `stock-config/.sysupgrade`; the prerm takes out those whose paths it deleted.
- **The K1 image is OpenWrt plus the package.** One recipe, `package/startwrt/Makefile`, builds `startwrt` — what stock OpenWrt installs — and `startwrt-image` (`@TARGET_spacemit`), which the diffconfig selects: the factory configuration, the fw4 include links adoption makes on a package install, the serial setup console, the reset button, eMMC flashing's tools and the `/var/log/` keep entry. `openwrt-setup.sh` copies the package into the tree and `make start-wrt-image` builds it with the riscv64 binary; nothing is staged into `openwrt/files/`. Something a stock router must never get belongs in `startwrt-image`, and everything else in `startwrt`.
- **StartWRT's dependencies live in `DEPENDS` alone.** A program the binary or a shipped script runs comes from a package in `startwrt`'s `DEPENDS`, unless stock OpenWrt's default image already carries it (`DEFAULT_PACKAGES` in OpenWrt's `include/target.mk`); one only an image runs goes in `startwrt-image`'s. `build/openwrt.diffconfig` holds the K1's hardware, LuCI and build choices, and takes StartWRT's dependencies through the package.
- **Factory defaults belong in the read-only image.** `startwrt-image`'s `install-overlay` puts `backend/firstboot_config/` and the K1's `inittab` in `rootfs-overlay/`, which OpenWrt's `default_postinst` applies after apk unpacks the packages that own `/etc/config` and `/etc/inittab`. A fresh flash or reset uses those baked defaults. A settings-preserving upgrade or reflash restores the router's settings over them.
- **Adopt copies no config files — it asserts an audited requirement set on every run** (`backend/ctrl/src/adopt/assert.rs`). A package install lands on someone's working router, so anything StartWRT doesn't strictly require is left untouched; a requirement the router's config contradicts is a **conflict** (`report.conflict(file, found, requirement, remedy)`) — enumerated by `adopt.status`, refused by `apply` unless the user passed `resolveConflicts` (or `--resolve-conflicts`), and then replaced with exactly the stated `remedy`; a conflict with no remedy blocks. Never resolve by default, and never fix a conflict without recording it first. **When you add a daemon dependency on a UCI option, add it to `assert.rs` and to `backend/firstboot_config/` in the same change** — `firstboot_config_satisfies_every_assertion` checks the image's baked config against the package's assertions, and is the only thing keeping the two from drifting.
- Cross-frontend/backend changes: update `API_CONTRACT.md`, the Rust handler, the committed bindings (`make start-wrt-rpc-bindings`), `web/src/app/services/api/api.service.ts`, and **both** `live-api.service.ts` and `mock-api.service.ts` together. Skipping any breaks the contract.

## Live bench

A developer may keep a physical test router that you can drive yourself. Its details are
**local and never committed** — an untracked `CLAUDE.local.md` at the repo root says whether
this machine has one and describes it. With no such file and no virtual bench, there is no
bench: say what you would have tested and stop.

A **virtual bench** — the image under QEMU in a rig, [`bench/virt/`](bench/virt/README.md) —
stands in for the physical one: `bench.sh` drives it with `WRT_RIG` set to the rig's SSH
alias, and the protocol below applies unchanged. It deploys only an image built with its
QEMU drivers, and adds to Out of reach the K1 Ethernet, UART, I²C, GPIO and boot-ROM paths;
its README lists them. In it, the rig is the WAN-side client.

### Topology

- **`wrt-bench`** — an SSH alias for the router under test, reached as `root` at its WAN
  address on the bench's own management port (`bench.sh mgmt`, 2222 by default): a second
  dropbear plus a `bench_mgmt_ssh` firewall rule admitting this machine alone. Remote Access
  never governs that port, so ports 22, 80, and 443 behave exactly as the product sets them
  and every Remote Access mode is testable. The router sits behind an upstream NAT whose LAN
  this machine is on, and **this machine is the WAN-side client** for every inbound test.
- **`os-bench`** — an SSH alias for a StartOS server wired to a router LAN port, reached as
  `start9` through `ProxyJump wrt-bench`. It is the real LAN client for anything StartOS and
  StartWRT negotiate (PCP/UPnP, DNS injection, SNI, port-check probes, hairpin to published
  domains), and optional for anything else. Run `start-cli` on it as
  `ssh os-bench 'sudo start-cli …'`.
- **Synthetic LAN clients** — network namespaces _on the router_, each a veth port on `br-lan`
  with its own MAC and profile VLAN, leasing from the router's own dnsmasq. Use them for
  anything needing more than one client or a specific profile. They carry only the router's
  BusyBox tools, and a `network` restart detaches them — re-run `lan-client up` after one.
- **Serial console** — `/dev/wrt-console` on this machine: boot output, panics, and hangs, and
  a root shell once `bench.sh console login` answers its `login` prompt. It is the recovery
  path whenever SSH is gone.
- **Web UI and RPC** — `bench.sh ui rpc <method>` exercises legacy signed HTTP with a key
  enrolled through the daemon's login. It sends the request through SSH for local execution
  against the router's LAN address. `bench.sh ui tunnel`
  puts the UI at `https://127.0.0.1:8443/` for a headless browser. Both work whatever Remote
  Access is set to.

[`bench/bench.sh`](bench/bench.sh) drives all of it; `bench.sh --help` lists the commands.
Run `bash projects/start-wrt/bench/bench.test.sh` from the repo root for the harness's
host-mocked regression tests; they need Bash, Node.js, and the root npm dependencies, not a
physical bench. Build the shared SDK core first with
`make -C shared-libs/ts-modules/start-core dist`; the tests and `bench.sh ui` use its
CommonJS `auth.signRequest` for HTTP compatibility signing.
Its state — the console log, config snapshots, and the UI signing key — lives in
`~/.local/state/startwrt-bench/`, outside the repo. A snapshot is a `sysupgrade` backup:
it holds the router's password hash and private keys, so it never leaves that directory.
The router's root password — the UI and console login — lives in
`~/.config/startwrt-bench/root-password` (mode 600), which the script reads.

### Out of reach

The bench cannot exercise these. `CLAUDE.local.md` adds what a particular bench lacks, such
as what its upstream router offers.

- **Wi-Fi** — no Wi-Fi client: association, password-to-profile assignment, schedules, RF.
- **Sources on the public Internet** — the only WAN-side client sits on a private upstream
  network: global-source Remote Access, port forwards and hostname routes reached from the
  Internet, ACME and DDNS against a real zone.
- **A second WAN-side client or an inbound VPN peer** — either needs root on this machine.
- **Upstream conditions** — PPPoE, static WAN, CGNAT, a lost WAN link, prefix delegation;
  `ifdown wan` on the router stands in only partly.
- **Outbound VPN** — needs a server off the bench.
- **Flashing and release** — the setup wizard's flash, eMMC and boot-partition provisioning,
  OTA from a registry, buttons and LEDs.
- **Per-port profiles** — one LAN port; synthetic clients stand in for the others.
- **Real clients** — phones, browsers other than headless Chromium, real-OS DHCP
  fingerprints.

### Protocol

1. **Map the regression surface** from the diff before touching the bench. List everything
   the change can reach beyond its own feature: other callers of what it changed, each UCI
   config it writes and each service it reloads, the nft chains and include files it touches,
   shared `start-core` code (StartOS and StartTunnel run it too), boot and init paths (test
   across a reboot), and anything only the image carries — `startwrt-image`,
   `firstboot_config/`, the diffconfig, the OpenWrt delta — which only a flashed image
   exercises, upgraded with settings kept: a config file such as `/etc/inittab` survives the
   upgrade and shadows the new one. Every item gets a live test in step 6 or a line in the
   report saying why it was only reasoned about. An item under [Out of reach](#out-of-reach)
   is named as untested, with the manual test or setup that would cover it.
2. **Preflight.** `bench.sh preflight`, then `bench.sh console start`. Pass `--with-os` when
   the change touches anything StartOS and StartWRT negotiate; without it an unreachable
   `os-bench` is only noted. A failed check you cannot fix is the first thing you report, not
   something to work around.
3. **Snapshot** before changing any router config: `bench.sh snapshot save <branch-topic>`.
4. **Deploy.** `make start-wrt-update STARTWRT_REMOTE=wrt-bench`, then `bench.sh deployed` —
   a test run against a binary you did not confirm is not evidence.
5. **Drive the scenario** a user would meet, from the side they would meet it: inbound from
   this machine, outbound and LAN-side from `os-bench` or a synthetic client, the UI from a
   headless browser through `bench.sh ui tunnel`. Drive an RPC handler through
   `bench.sh ui rpc` as well as `startwrt-cli`: the CLI runs a handler in its own
   short-lived process unless it is registered with `.with_call_remote::<CliContext>()`,
   which sends it to the daemon; the UI always runs it in the daemon. Reproduce a bug on the
   old binary first when you can; a fix that passes a test which never failed has proven
   nothing.
6. **Test for regressions.** Drive each item from step 1, then `bench.sh smoke` — the standing
   checks every deploy must pass whatever it changed. Run `smoke` again after a reboot when
   the change touches boot, init, or anything written at startup.
7. **Collect evidence** from the router, not only from the client: `nft list ruleset`,
   `uci show <config>`, `logread -e startwrt`, `ubus call …`, the console log across reboots.
8. **Clean up.** `bench.sh lan-client down --all`; `bench.sh snapshot restore <label>` if the
   test changed config the next session should not inherit; undo anything you registered on
   `os-bench` (a domain, a port forward, an installed package).
9. **Report** what you verified and how, the regression surface and which of it you drove
   live, what you did not verify and why, and the **physical actions left for the
   developer** — nothing else is handed back.

### Rules

- **Keep the console running** before any change that can cut SSH: WAN, firewall input,
  dropbear, a reboot. If SSH does not come back, recover over the console (`console login`,
  then `console run`).
- **The router password stays in its file.** Never print it, put it on a command line, or
  write it anywhere else — not in a log, a report, `CLAUDE.local.md`, or a commit.
- **The management port is not under test.** Never remove `dropbear.bench` or
  `firewall.bench_mgmt`, and never use its port in a test. A scan of the WAN shows it open to
  this machine; that is the bench, not the product.
- **A bench router's backups stay with it.** They carry the management port and the bench
  key; never restore one onto another router. `bench.sh mgmt remove` strips the port before
  the router leaves the bench.
- **Ask first** for anything that flashes firmware (`sysupgrade` of an image, eMMC or boot
  partitions), installs packages on the router (it alters the image under test), or touches a
  host other than `wrt-bench` and `os-bench`.
- **A changed host key is a stop**, except for the router right after a reflash the developer
  just did, which regenerates it: then clear the stale entry with `ssh-keygen -R`.
- **Nothing about the bench enters git** — no addresses, hostnames, MACs, keys, or captures in
  code, commits, PR bodies, or issues. Refer to the aliases.
- **Stays manual:** a router neither SSH nor the console can reach, reflashing and the
  setup wizard's flash, Wi-Fi association from real devices and RF behaviour, anything
  board-physical (buttons, LEDs, cabling).

### One-time setup (developer)

1. **Key.** `ssh-keygen -t ed25519 -N '' -C startwrt-bench -f ~/.ssh/id_ed25519_wrtbench`.
   Add the public half to the router in the StartWRT UI's SSH keys, and to StartOS under
   `System > SSH Keys`. Give the router's WAN a DHCP reservation on the upstream router so the
   address holds.
2. **SSH aliases** in `~/.ssh/config`:

   ```
   Host wrt-bench
     HostName <router WAN address>
     Port 2222
     User root
     IdentityFile ~/.ssh/id_ed25519_wrtbench
     IdentitiesOnly yes
     ServerAliveInterval 5
     ServerAliveCountMax 3
   Host os-bench
     HostName <StartOS LAN address>
     User start9
     ProxyJump wrt-bench
     IdentityFile ~/.ssh/id_ed25519_wrtbench
     IdentitiesOnly yes
   ```

   Then set Remote Access to When behind NAT. A fresh router defaults to Never and this
   machine reaches only its WAN side, so set it in the UI from a LAN device or over the
   console:

   ```
   bench.sh console run 'uci set startwrt.preferences.remote_access=behind-nat && uci commit startwrt && startwrt-cli system apply-remote-access'
   ```

   Then run `bench.sh mgmt install`, which reaches the router on port 22 and adds the
   management port. Repeat both after a fresh reflash, and `mgmt install` alone when this
   machine's address changes.

3. **Console access**, scoped to one adapter rather than the `dialout` group. Read the
   adapter's IDs with `udevadm info -a -n /dev/ttyUSB0 | grep -m3 -E 'idVendor|idProduct|serial'`,
   then write `/etc/udev/rules.d/99-wrt-console.rules` and replug the adapter:

   ```
   SUBSYSTEM=="tty", ATTRS{idVendor}=="<vid>", ATTRS{idProduct}=="<pid>", OWNER="<you>", MODE="0600", SYMLINK+="wrt-console"
   ```

   Pin it to one adapter with `ATTRS{serial}=="<serial>"`, or, when the adapter reports no
   serial, with `ENV{ID_PATH}=="<path>"` from `udevadm info -q property -n /dev/ttyUSB0`,
   which ties it to that USB port. Every process running as you then reaches the router's
   `login` prompt and, during boot, the U-Boot prompt, which can write flash.

4. **Router password** for the UI and console login, typed where no transcript records it:

   ```sh
   install -d -m 700 ~/.config/startwrt-bench
   (umask 077; read -rsp 'Router password: ' p; echo; printf '%s\n' "$p" >~/.config/startwrt-bench/root-password)
   ```

5. **`CLAUDE.local.md`** at the repo root (gitignored by `*.local.md`), loaded by every Claude
   Code session in that checkout. A worktree needs its own copy.

   ```markdown
   # Local bench

   This machine has a StartWRT live bench — see projects/start-wrt/AGENTS.md "Live bench".

   - Router: `wrt-bench`, LAN <subnet>, profiles and VLANs: <…>
   - StartOS client: `os-bench` on router port <n>, profile <name>, domains: <…>
   - Upstream: <what the upstream router can and cannot do — IPv6, PCP/UPnP, hairpin>
   ```

6. **Permissions** in `.claude/settings.local.json` (gitignored), so a session is not stopped
   at every command. This grants unprompted root on the bench router and sudo on the bench
   server:

   ```json
   {
     "permissions": {
       "allow": ["Bash(projects/start-wrt/bench/bench.sh:*)", "Bash(ssh wrt-bench:*)", "Bash(ssh os-bench:*)", "Bash(make start-wrt-update STARTWRT_REMOTE=wrt-bench)"]
     }
   }
   ```

## Sub-scopes

- [`backend/AGENTS.md`](backend/AGENTS.md) — Rust workspace (ctrl, uciedit, uciedit_macros)
- [`web/AGENTS.md`](web/AGENTS.md) — Angular + Taiga UI frontend

## Contributor workflow

Run commands from the repo root unless a block explicitly changes directory.

## Backend (Rust)

The three crates (`startwrt-core`/`ctrl`, `uciedit`, `uciedit_macros`) are members of the root
Cargo workspace.

```bash
cargo build -p startwrt-core --bin startwrt                     # host build of the daemon+CLI binary
cargo check -p startwrt-core --bin startwrt                     # fast type-check
cargo test  -p startwrt-core -p uciedit -p uciedit_macros       # all start-wrt unit tests
make start-wrt-test                                              # mocked deploy and containerized Rust tests
```

`startwrt-core` depends on the shared `start-core` crate (aliased as `startos`), plus the
vendored `rpc-toolkit` and `imbl-value`. For dev authentication set `STARTWRT_DEV_PASSWORD` to
bypass `/etc/shadow`.

> The host build embeds the web UI via `include_dir!`. Without a prior web build (below),
> `build.rs` creates an empty `projects/start-wrt/web/dist/startwrt/browser/` and the binary
> embeds no UI — run the web build first, or build the full binary with `make start-wrt`.

## Frontend (Angular, in the root workspace)

The web app is the `start-wrt` project in the root Angular workspace — it shares the root
`package.json`/`node_modules`/`tsconfig.json`. Run everything from the repo root:

```bash
npm ci                  # install the whole workspace
npm run build:deps      # build the file: deps (@start9labs/start-core, patch-db client) — once after install
cp projects/start-wrt/web/config-sample.json projects/start-wrt/web/config.json  # once; config.json is gitignored
npm run start:wrt       # dev server (mock API while config.json has useMocks: true) — stamps config.json first
npm run build:wrt       # production build → projects/start-wrt/web/dist/startwrt/browser/
npm run check:wrt       # type-check
npm run check:i18n:wrt  # i18n dictionary check
```

## Building / deploying (via the root Makefile)

start-wrt's targets live in [`build.mk`](build.mk) (included by the root `Makefile`):

`make start-wrt-rpc-bindings` regenerates the committed RPC and streaming bindings;
`make start-wrt-rpc-bindings-check` regenerates them and rejects drift. Both run the
native-target generator inside the selected shared Rust builder with Cargo's `bindings`
profile (unoptimized, no debug info, nonincremental), then format the output with the
host's Prettier. Native bindings and tests select the host sysroot independently of
cross-build `ARCH`. StartWRT's shared builder alias sets `DISABLE_RVA23=1` for bindings,
tests and cross-compilation. The router binary retains its explicit scalar K1 flags,
compiler wrappers and final ISA check. Product builds consume the committed bindings
and retain their selected `PROFILE`.

| Target                                              | Description                                                                                               |
| --------------------------------------------------- | --------------------------------------------------------------------------------------------------------- |
| `make start-wrt`                                    | web → riscv64 binary (cross-compiled via dockerized cargo-zigbuild)                                       |
| `make start-wrt-openwrt-setup`                      | fetch/reset the pinned OpenWrt tree, apply the Start9 delta, feeds/config/download                        |
| `make start-wrt-image`                              | full flashable OpenWrt image → `results/` (**hours**)                                                     |
| `make start-wrt-update STARTWRT_REMOTE=root@IP`     | deploy binary over SSH (default `root@192.168.0.1`)                                                       |
| `make start-wrt-aarch64`, `make start-wrt-x86_64`   | web → aarch64 or x86_64 binary for the apks (same dockerized cross-build)                                 |
| `make start-wrt-apk`                                | those binaries → one apk per package architecture in `STARTWRT_APK_ARCHES`, via the pinned upstream SDK   |
| `make start-wrt-update-apk STARTWRT_REMOTE=root@IP` | build and install the router's apk over SSH, on stock OpenWrt or K1 firmware (`STARTWRT_REMOTE` required) |
| `make start-wrt-clean`                              | remove start-wrt build artifacts                                                                          |

Image CI checks both package manifests, the baked factory files and the serial console before boot.
`make start-wrt-ca-test` checks the built image's certificate stores: they must exclude
emSign ECC Root CA - G3 and keep ISRG Root X1. It needs a completed `make start-wrt-image`
and OpenSSL; image CI runs it after the build. A failed incremental build can leave the
previous rootfs; the check verifies its certificates, not image freshness.
`STARTWRT_CA_ROOTFS` selects an unpacked image root for artifact verification.

The OpenWrt image build needs a consistent environment — Docker is recommended; native builds
on some distros fail silently.

Deployment is atomic (temp file → sync → rename → daemon restart). The web UI is embedded in
the binary, so deploying the binary updates everything.

## Cutting a release

StartWRT is a first-class project of the monorepo-wide release tool,
[`scripts/manage-release.sh`](../../scripts/manage-release.sh) (the `wrt` kind). The version is
read from `backend/ctrl/Cargo.toml`; the git tag / GitHub release is `start-wrt/v<version>`.
Releases stage through a beta registry before promotion to production, mirroring the OS.

1. Set the release version in `backend/ctrl/Cargo.toml`, add changelog fragments under the
   root rules, including each fragment's explicit `release-notes` selection. The release
   manager may add necessary `## Important` notices at `release-notes/<version>.md`;
   Highlights compile from selected fragments. Land release inputs on `master`.
2. Run the **start-wrt** workflow with `deploy: release`. It builds the OpenWrt image and the
   OpenWrt packages (`startwrt-*.apk`, kept 90 days as run artifacts), uploads the images to
   `s3://startwrt-images`, signs the packages into the **beta feed** (`apk/beta/` in that bucket,
   with the alpha apt key's P-521 signing subkey from the `APT_GPG_PRIVATE_KEY` secret), and registers + indexes the version into the **beta
   registry** (signing with the `DEV_KEY` repo secret). It deploys only once both builds pass.
   A tester writes `https://wrt.packages.start9.com/apk/beta/<architecture>/packages.adb`
   to `/etc/apk/repositories.d/startwrt.list`, installs the key from `apk/beta/startwrt.pem`
   as `/etc/apk/keys/startwrt-beta.pem`, then selects the repository package with
   `apk --update-cache add --upgrade startwrt`. Adding by name replaces any local APK pin.
   Beta routers that run the Start9 firmware — any router whose UCI
   `startwrt.system.registry` points at the beta registry (`uci set startwrt.system=system;
uci set startwrt.system.registry=<beta url>; uci commit startwrt`) — now soak the version as a
   normal OTA update. (If the register step failed or must be redone, the manual fallback is
   `RUN_ID=<the deploy run> ./scripts/manage-release.sh pull-gha start-wrt` followed by
   `./scripts/manage-release.sh register start-wrt` — needs `gh`, `start-cli`, and
   `~/.startos/id.key.pem`.)
3. Once the version has soaked, cut the release from the repo root (needs `gh`, `gpg` with the
   Start9 org key, `b3sum`, `start-cli`, `~/.startos/id.key.pem`, `s3cmd` for the StartWRT
   bucket, and the feed's production key at `~/.startos/startwrt-apk.key.pem` or
   `STARTWRT_APK_KEY`). The feed uses the pinned Linux x86_64 OpenWrt SDK and `zstd` to unpack it:

   ```
   RUN_ID=<the deploy run> COMMIT=<the commit it built> ./scripts/manage-release.sh release start-wrt
   ```

   This runs pre-check → pull the images from the beta registry (signature-verified), and one
   package per architecture `build.mk` lists — from the GitHub release once it carries them all,
   otherwise from the deploy run, which must have built both the registered images and the tagged
   commit → attach the packages to a draft GitHub release carrying the picked, edited, and
   translated notes (needs the `claude` CLI unless `NO_TRANSLATE=1`) → tag → publish the GitHub release → set those notes and promote beta →
   production → sign the packages into the **stable feed** (`feed`, which refuses a key other than
   the one the tagged packages trust; pre-check checks it first) → sign. The stable publisher records
   the release as published after every architecture's index uploads. See `manage-release.sh --help`
   for the individual subcommands (`pull-gha`, `register`, `index`, `feed`, `sign`, `cosign`, …) and env
   vars (`STARTWRT_SOURCE_REGISTRY`, `STARTWRT_TARGET_REGISTRY`, `STARTWRT_COMPAT_FLOOR`,
   `STARTWRT_APK_KEY`, `FORCE=1` to re-run an idempotent release).

The feed keys are the P-521 signing subkeys of Start9's OpenPGP keys: `apt/start9.gpg`'s signs
the stable feed (build.mk's `STARTWRT_FEED_KEYRING`) and `apt/start9-alpha.gpg`'s the beta feed.
apk reads PEM keys, which `build/apk-key.mjs` derives from a keyring's one unrevoked P-521 signing
subkey: `public <keyring>` gives the key a package installs, and `secret <keyring>` turns
`gpg --export-secret-subkeys` output into the PEM `STARTWRT_APK_KEY` names
(`STARTWRT_APK_KEY_PASSPHRASE` unlocks a protected export). To add one, run
`gpg --quick-add-key <primary fingerprint> nistp521/ecdsa sign` and commit the keyring's new public
export under `apt/`, in binary (`gpg --export` without `--armor`): apt and GnuPG refuse an armored
`.gpg` keyring. For the alpha key, also update the `APT_GPG_PRIVATE_KEY` secret.
`debian/publish.sh` signs apt releases with the primary key, which a signing subkey leaves in place.
Replacing the production subkey requires migrating installed routers' trust before switching the feed signer.

## OpenWrt tree (pinned upstream + patches + overlay)

`openwrt/` is **not** a submodule, **not** a fork, and **not even a git repo** — it's a
disposable, gitignored build workspace (think `node_modules/`) that `build/openwrt-setup.sh`
rebuilds. Every setup run:

1. Downloads the upstream release tarball pinned in
   [`build/openwrt-version`](build/openwrt-version) (`OPENWRT_VERSION`, integrity-checked
   against `OPENWRT_TARBALL_SHA256`; cached at `openwrt/dl/openwrt-v<ver>.tar.gz`) and
   extracts a pristine tree, discarding any local edits. Generated state the tarball doesn't
   provide (`dl/`, `feeds/`, `build_dir/`, `staging_dir/`, `bin/`, `.config`, signing
   keys, …) is carried over, so caches are preserved. A leftover `files/` is dropped:
   OpenWrt would copy it over every image.
2. Applies [`openwrt-patches/`](openwrt-patches/) with `patch -p1` — the Start9 modifications
   to upstream files.
3. Rsyncs [`openwrt-overlay/`](openwrt-overlay/) over the tree — the _added_ files
   (mirroring upstream layout): `target/linux/spacemit/` (the K1 target, including its
   `patches-6.18/` kernel patches), `package/boot/{opensbi,uboot}-spacemit/`, the generic
   6.18 kernel stubs, one mac80211 build patch, an mt76 patch, and a wireless-regdb patch. Additions live as plain files, not
   patches, so upstream bumps can never conflict with them. Most of this tree comes from
   SpaceMiT's BSP and from OpenWrt, and it is GPL-2.0-only rather than MIT — see
   [`openwrt-overlay/README.md`](openwrt-overlay/README.md) before editing it.
4. Copies [`package/startwrt/`](package/startwrt/) to `package/startwrt/`, where the image
   build selects `startwrt-image`. `make start-wrt-image` refreshes that copy before each
   build, so a change to the package needs no setup run.

`./projects/start-wrt/build/openwrt-setup.sh --tree-only` (from the repo root) runs only the
tree rebuild — useful offline (once the tarball is cached) and for testing.

**Changing the OpenWrt delta.** Never keep work inside `openwrt/` — the next setup run
discards it. To add files, edit `openwrt-overlay/` (or prototype in the workspace, verify,
then copy the files into the overlay at the same relative path). To modify an upstream file,
edit it in the workspace, verify, then regenerate the patch against the pristine copy pulled
straight from the cached tarball:

```bash
cd projects/start-wrt
tar -xzf openwrt/dl/openwrt-v<ver>.tar.gz openwrt-<ver>/<path> -O > /tmp/pristine
diff -u /tmp/pristine openwrt/<path> \
  | sed -e 's|^--- .*|--- a/<path>|' -e 's|^+++ .*|+++ b/<path>|' \
  > openwrt-patches/000N-<name>.patch
```

(Keep the explanatory header block above the diff — patch tooling ignores everything before
the first `---`/`diff` line.)

A patch to a package's own directory (its `Makefile` or `files/`) does not invalidate that
package's build stamp in the carried-over `build_dir/`, so an incremental image reinstalls the
stale package. Run `make -C projects/start-wrt/openwrt package/<path>/{clean,compile}` before
re-imaging; CI builds from a clean workspace and is unaffected.

**Bumping the upstream release.** Update both values in `build/openwrt-version` (the new
version and the sha256 of its tag tarball — download it once and `sha256sum` it), set each
feed in [`build/feeds.conf`](build/feeds.conf) to the `^<commit>` the tag's own
`feeds.conf.default` names (the feeds are pinned to the release, not the branch), run
`make start-wrt-openwrt-setup`, and rebuild the image. Run
`./projects/start-wrt/build/build-apk.sh --pin` as well: it re-pins the SDK that packages the
apk ([`build/openwrt-sdk-version`](build/openwrt-sdk-version)) to the same release. If a
patch no longer applies, fix the affected file in the workspace by hand and regenerate that patch as above; either way, refresh
each patch's `Applies to:` header line to the new version. The overlay needs
attention only if upstream grew a conflicting path (the spacemit target dir is ours alone, so
this is rare). Commit the pin bump + feed pins + SDK pin + refreshed patches + a changelog
fragment as one ordinary PR.

**Bumping the kernel.** The K1 kernel is a mainline stable release plus the SpaceMiT vendor
delta, the way every OpenWrt target pins its kernel. The delta comes from
[jmontleon/kernel-ark](https://gitlab.com/jmontleon/kernel-ark), whose
`fedora-6.18.<n>-riscv-k1.*` branches carry the K1 work rebased onto each 6.18 stable release.
[`openwrt-overlay/target/linux/generic/kernel-6.18`](openwrt-overlay/target/linux/generic/kernel-6.18)
names the release (`LINUX_VERSION-6.18`) and the sha256 of its kernel.org tarball
(`LINUX_KERNEL_HASH-6.18.<n>`).
[`build/gen-kernel-patch.sh`](build/gen-kernel-patch.sh) pins the vendor tree by commit
(`VENDOR_URL`, `VENDOR_REF`) and generates
`openwrt-overlay/target/linux/spacemit/patches-6.18/0000-spacemit-k1-vendor-kernel.patch`
from it. It reverts the Fedora packaging and patches in its `FEDORA` list to mainline and leaves
out the vendor drivers in its `EXCLUDE` list. Never edit that patch by hand.
To move the kernel:

1. Set `VENDOR_REF` to the new vendor commit, never a branch name: its branches are republished.
   Set `LINUX_VERSION-6.18` to the `SUBLEVEL` in that commit's top-level `Makefile`, and rename
   the hash line to match.
2. Take the tarball's sha256 from kernel.org's signed `sha256sums.asc`
   (`https://cdn.kernel.org/pub/linux/kernel/v6.x/`), check its signature, and record it.
3. Run `projects/start-wrt/build/gen-kernel-patch.sh`. It fails if the vendor tree is a
   different sublevel, still references an excluded driver, or adds Red Hat lines outside
   `FEDORA`. It lists every path new to the patch; add any that carries only Fedora changes to
   `FEDORA` and rerun.
4. Re-check `patches-6.18/0006` and `0007`, the flowtable fixes carried until 6.18.y has its
   own. Both still apply over an upstream fix that changes what they do, so read the new
   release's `net/netfilter/nf_flow_table_path.c` and `nf_flow_table_ip.c`, then drop or rework
   them.
5. Rebuild the image and bench it, including offloaded traffic to a Wi-Fi client and to a wired
   client on a single-profile router. Commit the version, hash, regenerated patch, and a
   changelog fragment together.

The K1 config (`openwrt-overlay/target/linux/spacemit/k1-sbc/config-6.18`) also carries the
drivers the [virtual bench](bench/virt/README.md) boots with: `PCI_HOST_GENERIC`, `VIRTIO_PCI`,
`MMC_SDHCI_PCI`, `VIRTIO_CONSOLE`, `HW_RANDOM_VIRTIO` and `RTC_DRV_GOLDFISH`. A kernel bump or
config refresh keeps them, or images stop booting under QEMU.
