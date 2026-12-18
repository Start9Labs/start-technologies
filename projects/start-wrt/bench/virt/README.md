# Virtual bench

A StartWRT router emulated by QEMU, for the bench protocol in
[`../../AGENTS.md`](../../AGENTS.md#live-bench) without a physical router.

The router runs the shipped image unchanged: the K1 kernel and rootfs boot on QEMU's riscv64
`virt` machine, with a CPU limited to the K1's ISA (RVA22 with V at `vlen=256`, the extensions
`build/zigcc-k1.sh` targets, and no Zfhmin). The K1 kernel config carries the drivers that
machine needs: virtio-pci, the generic PCI host, SDHCI over PCI, the virtio console, virtio-rng,
and the Goldfish RTC. Each binds only to a `virt` device; none probes on the board.

## Pieces

- **The rig** — a Linux host or container that owns a network namespace and runs
  [`rig.sh`](rig.sh) as root, with QEMU 11 or later (Debian 13: `qemu-system-riscv` from
  trixie-backports). It runs QEMU under a supervisor and keeps the router's disks, console log,
  and disk snapshots in the root-only `/var/lib/startwrt-rig`. Runtime sockets and PIDs live
  in `/run/startwrt-rig`. Emulation needs no KVM.
- **[`incus-rig.sh`](incus-rig.sh)** — creates a rig in an Incus container (`images:debian/13`),
  installs an image, provisions the router, saves a `baseline` disk snapshot, and starts the
  router as a systemd unit that powers it off cleanly when the container stops. A copy of the
  stopped container boots its own router.
- **`bench.sh` with `WRT_RIG`** — set to the rig's SSH alias, the console commands read the
  rig's console log and type through the rig, and `smoke` runs its WAN-side checks from the rig.
  Everything else works as on the physical bench.

## The emulated board

| Board part     | Emulation                                                                                                            |
| -------------- | -------------------------------------------------------------------------------------------------------------------- |
| eMMC           | QEMU `emmc` on an SDHCI PCI controller (`mmcblk0`) with 4 MiB boot partitions; 16 GiB user area (`EMMC_SIZE`)        |
| microSD        | QEMU `sd-card` on a second controller (`mmcblk1`), 8 GiB (`SD_SIZE`), present only while inserted                    |
| U-Boot         | `rig.sh` loads `Image.itb` from the boot media's `bootfs` at every boot, microSD first, with the K1 env's bootargs   |
| Serial console | `hvc0` on virtio-serial, typed through `console.sock`; it and the firmware UART append to `console.log`              |
| `eth0`, `eth1` | virtio-net on fixed PCI slots: `eth0` (LAN) on the rig's `wrt-lan` bridge, `eth1` (WAN) on `wrt-wan`                 |
| Reboot         | QEMU exits; the supervisor reloads the kernel from the boot media and boots again. A guest poweroff stops the router |

`rig.sh install` writes an image onto a fresh eMMC as the setup wizard's flash does: raw copy,
backup GPT moved to the end, `rootfs_data` grown to fill it. The router then boots installed,
in the factory-reset state, and provisions boot0 on the emulated eMMC as it does on the board.
`rig.sh provision` logs in at the console, sets the admin password, adds SSH keys and the rig's
own, sets Remote Access, and with `--mgmt-port` opens the bench's management port to the rig
through [`../mgmt-install.sh`](../mgmt-install.sh), the script `bench.sh mgmt install` runs.
Provisioning that port requires port 22 to be open from the rig. Incus passes the password over
stdin; the rig does not keep a copy. The rig remembers the router's SSH host key across reboots
and snapshots. `rig.sh sd insert` boots an image from microSD instead, in setup mode, with the
eMMC as the wizard's flash target.

`rig.sh stop` powers the router off over its provisioned management SSH port, independently of
Remote Access, and tries port 22 if the management port does not answer. It kills QEMU if SSH
cannot shut it down; a kill loses the overlay's unsynced writes. Once the systemd unit is
installed, stop and start the router through that unit to keep shutdown under its control.

### WAN

- **`--wan sim`** (the default) runs the upstream in the rig: DHCPv4, stateless RA, and NAT out
  the rig's default route on `10.231.0.0/24` and `fd00:231::/64`. The router's WAN is always
  `10.231.0.2`, and the rig is the WAN-side client: reach the router through `ProxyJump` to it.
- **`--wan uplink:IFACE`** bridges the router's WAN onto a rig interface. With `--wan uplink`,
  `incus-rig.sh` adds an Incus NIC for that bridge. Provisioning needs a private IPv4 path
  from the rig's management interface to the router's WAN address on the selected network.
  `wan-addr` reports the address provisioning recorded; a copy of the rig leases a new one.

A rig start rebuilds its bridges and attaches only the uplinks selected for that start.
The simulated DHCP server, router advertisements, and NAT stay off a bridged uplink.

## Out of reach

The virtual bench reaches what the physical bench does, except:

- the K1 Ethernet driver (`k1x-emac`) and its VLAN frame-size patch, the PXA UART, I²C (no
  EEPROM: the AP stays down, as on an unprogrammed board), GPIO, LEDs and buttons;
- U-Boot and the BootROM: `rig.sh` loads the kernel itself, so a broken FSBL or U-Boot env
  still boots here;
- Wi-Fi;
- RVV misaligned-access traps: QEMU emulates the misaligned vector accesses the K1 kernel
  cannot, so `build/verify-isa.sh` stays the guard against vector code;
- performance and timing: emulation is several times slower than the board.

## Use

```sh
projects/start-wrt/bench/virt/incus-rig.sh create wrt-rig-1 --remote <remote> --project <project> \
  --image startwrt-<version>_spacemit-k1-sdcard.img.gz \
  --password-file ~/.config/startwrt-bench/root-password \
  --authorized-keys ~/.ssh/id_ed25519_wrtbench.pub
```

The image must carry the QEMU drivers above. After an authenticated management SSH command
succeeds on the restarted router, `create` prints the `wrt-rig` and `wrt-bench` SSH aliases.
Both WAN modes reach the management port through the rig.
Set `IdentityFile` on both aliases if the private key is not offered by `ssh-agent`. The rig's
address must be routable from this machine; otherwise reach it with
`ProxyCommand incus exec -T [--project P] <remote>:<name> -- socat -d0 - TCP:127.0.0.1:22`.
Verify both host keys on the first SSH connection before preflight:

```sh
export WRT_RIG=wrt-rig
projects/start-wrt/bench/bench.sh preflight
projects/start-wrt/bench/bench.sh smoke
```

Return the router to the provisioned state with
`ssh wrt-rig 'systemctl stop startwrt-rig && startwrt-rig snapshot restore baseline && systemctl start startwrt-rig'`.
`rig.sh --help` lists the rig's other commands.

`bash projects/start-wrt/bench/virt/rig.test.sh` exercises rig control and disk handling
with local fixtures. It needs Bash, Node.js, and `jq`.
