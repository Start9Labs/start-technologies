# Installing on Your Own OpenWrt Router

StartWRT can be installed as a package on a router already running stock upstream OpenWrt, instead of flashing a Start9 firmware image. This brings StartWRT to any ARM (aarch64) router that OpenWrt supports — the board support comes from your OpenWrt firmware; StartWRT arrives as an `apk` package on top of it.

> [!WARNING]
> This install method is **experimental** and currently intended for testing. Installing the package hands management of DNS, DHCP and the firewall to StartWRT, and moves LuCI to port 8080 behind StartWRT's own web UI. Your existing OpenWrt configuration is otherwise left alone.

## Requirements

- A router running **stock upstream OpenWrt 25.12 or newer** (the `apk` package manager — older opkg-based releases are not supported)
- An **aarch64** (64-bit ARM) device — for example anything on OpenWrt's `mediatek/filogic` target, such as the GL.iNet Flint 2
- SSH access to the router, and the `startwrt-…_aarch64_cortex-a53.apk` package file from Start9

## Install

1.  Copy the package to the router and install it:

        scp startwrt-*.apk root@192.168.1.1:/tmp/
        ssh root@192.168.1.1 apk add --allow-untrusted /tmp/startwrt-*.apk

    Dependencies (SmartDNS, WireGuard, and others) are installed automatically from your router's normal OpenWrt package feeds, so the router needs internet access during the install. `--allow-untrusted` is required because test builds are not signed by a key your router already trusts.

1.  The install runs `startwrt-cli adopt` automatically, which makes the changes listed under [What adopt changes](#what-adopt-changes) below — including moving LuCI to port 8080, so that StartWRT can answer on port 80.

    **Your LAN address does not change**, so your SSH session and browser stay connected. Your router's `/etc/config` files are snapshotted to `/etc/startwrt/stock-config/` first, along with a `.manifest` recording which of them existed.

1.  Open your router's usual address — `http://192.168.1.1` on a default OpenWrt setup — and log in with the router's **root password** (the one you set on OpenWrt). If you never set one, you are asked to create it. LuCI remains available at `/luci`.

### Previewing, and installing without adopting

`startwrt-cli adopt --dry-run` prints exactly what adoption would change on your router and writes nothing. To install the package without handing the router over yet, set the opt-out before installing:

    uci set startwrt.install=install
    uci set startwrt.install.auto_adopt=0
    uci commit startwrt
    apk add --allow-untrusted /tmp/startwrt-*.apk
    # …then, when you're ready:
    startwrt-cli adopt --dry-run
    startwrt-cli adopt

## What adopt changes

StartWRT only asserts the configuration it needs in order to work. Everything else — your hostname, timezone and NTP servers, firewall rules and policies, DHCP pool and reservations, SSH settings, LuCI preferences, Wi-Fi, and your board's port and bridge layout — is left exactly as it is.

| Config     | Change                                                                                                                     |
| ---------- | -------------------------------------------------------------------------------------------------------------------------- |
| `uhttpd`   | LuCI moves from port 80 to 8080, and gives up its HTTPS listeners; StartWRT serves both ports and proxies LuCI at `/luci`. |
| `dhcp`     | Ensures the LAN's DHCP section is named `lan`, and on the first adopt enables router advertisements and DHCPv6 on it.      |
| `firewall` | Creates a `wan` zone, or a zone covering the LAN, only if your router has none.                                            |
| `network`  | Sets `ip6assign` on the LAN if unset, and generates a ULA prefix if your router has none.                                  |
| `nlbwmon`  | Points bandwidth accounting at persistent daily archives, which the Devices page reads.                                    |
| `luci`     | Matches LuCI's `ubuspath` to uhttpd's, so the proxied UI keeps working.                                                    |

## What adopt requires

Adoption stops — changing nothing at all — if the router's layout is one StartWRT cannot manage. Each message names the fix; make it and run `startwrt-cli adopt` again.

- **An interface named `lan`.** StartWRT manages the LAN through a section with that literal name. Rename yours with `uci rename network.<yours>=lan; uci commit network`.
- **A static, private, /24 LAN address.** Profiles are derived as /24 subnets inside the LAN's block. A DHCP-addressed LAN (a dumb-AP deployment) is not supported.
- **Exactly one main dnsmasq instance.** StartWRT needs to know which one serves the LAN.

## Wi-Fi

Your board's radio definitions are left untouched. Configure the access point (SSID and password) from the StartWRT UI after installing — StartWRT does not enable an unsecured AP on its own.

## Updating

Registry-based OTA updates do not apply in this install mode — the [Updating](updating.md) flow is for Start9 firmware images, and StartWRT will not offer one here: a firmware update would flash a different device's image onto your board. To update, install the newer package the same way:

    apk add --allow-untrusted /tmp/startwrt-<new version>.apk

Your configuration is preserved; the adopt step recognizes an already-adopted router and only repairs anything missing.

## OpenWrt firmware upgrades

An OpenWrt `sysupgrade` keeps your configuration (StartWRT registers its state files with the config backup) but **removes installed packages**, StartWRT included — this is how OpenWrt package management works on all squashfs devices. After upgrading OpenWrt firmware, reinstall the StartWRT package; your settings are picked up as-is.

## Uninstall

    apk del startwrt

This stops StartWRT and hands DNS back to the stock services. Configuration changes StartWRT made are left in place — LuCI stays on port 8080 until you move it back.

To return the router to how it was configured before StartWRT, restore the snapshot taken at first install. The manifest records which files existed beforehand, so anything StartWRT created is removed rather than left behind:

    cd /etc/startwrt/stock-config
    while read -r name state; do
        case "$state" in
            present) cp "$name" /etc/config/"$name" ;;
            absent)  rm -f /etc/config/"$name" ;;
        esac
    done < .manifest
    reboot
