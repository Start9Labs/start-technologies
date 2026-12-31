# Installing on Your Own OpenWrt Router

StartWRT can be installed as a package on a router already running stock upstream OpenWrt, instead of flashing a Start9 firmware image. This brings StartWRT to any 64-bit ARM (aarch64) or x86 (x86_64) router that OpenWrt supports — the board support comes from your OpenWrt firmware; StartWRT arrives as an `apk` package on top of it.

> [!WARNING]
> This install method is **experimental**. Installing the package moves LuCI behind StartWRT's web server, turns off LuCI's own HTTPS listener, and announces `http://router.lan/` to devices on the LAN. Handing management of DNS, DHCP and the firewall to StartWRT is a separate, explicit step you confirm from the setup screen; until then LuCI keeps serving at its usual address.

## Requirements

- A router running **stock upstream OpenWrt 25.12 or newer** (the `apk` package manager — older opkg-based releases are not supported)
- An **aarch64** (64-bit ARM) or **x86_64** (64-bit x86) device — for example anything on OpenWrt's `mediatek/filogic` target, such as the GL.iNet Flint 2, or a PC on its `x86/64` target
- SSH access to the router
- Internet access on the router: StartWRT installs from Start9's package feed, and its dependencies from OpenWrt's

## Install

1.  Over SSH (`ssh root@192.168.1.1`), install Start9's signing key over HTTPS, then install or upgrade StartWRT from the feed:

    ```
    wget -O /etc/apk/keys/startwrt.pem https://wrt.packages.start9.com/apk/stable/startwrt.pem &&
      apk --update-cache --repository "https://wrt.packages.start9.com/apk/stable/$(cat /etc/apk/arch)/packages.adb" add --upgrade startwrt
    ```

    The first install trusts the HTTPS download of Start9's key. `apk` then verifies the feed against its trusted keys. The package adds Start9's feed for later updates; dependencies such as SmartDNS and WireGuard come from your router's normal OpenWrt feeds. `--upgrade` also updates the installed OpenWrt packages StartWRT depends on, such as `libubox` and `libmbedtls`, to the versions those feeds offer.

    Each StartWRT [GitHub release](https://github.com/Start9Labs/start-technologies/releases) also attaches one APK per architecture. Installing from a file pins that package in apk; the command above replaces that pin with the package name.

1.  The install moves LuCI behind StartWRT (so StartWRT can answer on port 80) and starts StartWRT in **guest mode**: it is not managing anything yet. LuCI keeps serving at the router's usual address — `http://192.168.1.1` or `http://openwrt.lan` on a default setup — exactly as before.

1.  Open **`http://router.lan/`** from a device on the LAN (devices that join the network are also pointed there by the standard captive-portal announcement, DHCP option 114). The name is announced when the LAN has a static address; on a router whose LAN is addressed by DHCP, adopt [from the command line](#from-the-command-line). If the router's root account has no password yet, you first create one (at least 12 characters); it is the router's root password, for SSH and LuCI too. You are then offered your router's Root CA, which lets your browser connect to `https://router.lan` securely; see [Trusting Your Root CA](trust-ca.md), or skip it. Then log in with the router's **root password**. The setup screen shows:
    - **StartWRT will change** — every change adoption makes, listed under [What adopt changes](#what-adopt-changes) below.
    - Notices about things that will limit StartWRT but don't stop it (no `wan6` interface, unnamed Wi-Fi sections, …).
    - **Conflicts with this router's configuration** — settings StartWRT cannot work with, each with what was _found_, what StartWRT _needs_, and what confirming would _replace it with_. See [What adopt requires](#what-adopt-requires). Tick **Replace the conflicting settings with StartWRT's** to allow those replacements; a conflict marked _no automatic fix_ has to be changed by hand (in LuCI or over SSH) — press **Check again** afterwards.

    **Confirm** applies the changes. **Your LAN address does not change** (unless you confirmed a conflict that replaces it), so your SSH session and browser stay connected. **Keep using LuCI** leaves the router as it is — you can come back to `http://router.lan/` any time.

    The install saves the configuration files adoption can change (`network`, `dhcp`, `firewall`, `uhttpd`, `luci`, `nlbwmon`, `upnpd`, `ddns` and `wireless`) to `/etc/startwrt/stock-config/`, along with a `.manifest` recording which of them existed. Confirming first brings that snapshot up to date with the files you changed or created since the install; `uhttpd` and `luci` stay as they were before the install.

1.  After confirming, StartWRT answers at the router's address and at `router.lan`; LuCI remains available at `/luci`.

### From the command line

The same flow is available over SSH, which is also how to adopt unattended:

```
startwrt-cli adopt --dry-run            # what would change, and every conflict
startwrt-cli adopt                      # apply; refuses (changing nothing) if there are conflicts
startwrt-cli adopt --resolve-conflicts  # apply, replacing the listed conflicts with StartWRT's settings
```

The root password is also StartWRT's login. When the root account has none, `startwrt-cli adopt` run from a terminal asks you to set one (at least 12 characters) before it applies.

To skip guest mode entirely — take the router over during the install — set the opt-in before the first [install step](#install):

```
touch /etc/config/startwrt
uci set startwrt.install=install
uci set startwrt.install.auto_adopt=1
uci commit startwrt
```

The setting applies to that one install. When the router has a conflict or its root account has no password, the install stays in guest mode, and the setup screen or `startwrt-cli adopt` finishes it.

## What adopt changes

Adopting edits a few configuration files, then hands parts of how the router runs to StartWRT. The setup screen lists all of it for your router before you confirm. Your hostname, timezone and NTP servers, the LAN's DHCP range, SSH settings, LuCI preferences, Wi-Fi radio definitions and board port layout stay as they are.

### Configuration edits

| Config     | Change                                                                                                                                                                                                                                                                                                                                         |
| ---------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `uhttpd`   | At install, LuCI moves from port 80 to port 8080 on the router itself, and gives up its HTTPS listeners; StartWRT serves both ports and proxies LuCI at `/luci`.                                                                                                                                                                               |
| `luci`     | At install, matches LuCI's `ubuspath` to uhttpd's, so the proxied UI keeps working.                                                                                                                                                                                                                                                            |
| `dhcp`     | Ensures the LAN's DHCP pool section is named `lan`, fills in a missing pool start, size or lease time with OpenWrt's defaults, and moves dnsmasq's lease file to `/tmp/dhcp.leases` if it was kept elsewhere. On the first adopt, enables router advertisements and DHCPv6 on the LAN. Adds a `router.lan` record pointing at the LAN address. |
| `firewall` | Creates a `wan` zone, or a zone covering the LAN, only if your router has none, and then a forwarding from the LAN's zone to `wan` unless one exists.                                                                                                                                                                                          |
| `network`  | On the first adopt, sets `ip6assign` on the LAN if unset. Generates a ULA prefix if your router has none.                                                                                                                                                                                                                                      |
| `nlbwmon`  | Points bandwidth accounting at persistent daily archives, which the Devices page reads.                                                                                                                                                                                                                                                        |
| `wireless` | On the first adopt, a radio with just one wireless interface, a disabled LAN access point, is switched off at the radio instead. The access point stays off.                                                                                                                                                                                   |

The Admin profile takes ownership of the stock LAN-to-WAN forwarding rule. The forwarding stays enabled until you change the profile's WAN access.

### How StartWRT runs the router

After you confirm, StartWRT also:

- **Serves LAN DNS and DHCP** from a new dnsmasq instance, `dns_lan`, that it rebuilds at every boot. On the first adopt, if the LAN address stays the same, it seeds `dns_lan` with compatible IPv4 leases from the old LAN instance when its lease file is available. Settings on your existing dnsmasq instance, such as upstream servers, rebind exceptions and drop-in files like ad blockers, stop applying to LAN devices. Firefox's built-in DNS over HTTPS is switched off on the LAN.
- **Adds its firewall rules.** DHCP servers and IPv6 router advertisements from other LAN devices are blocked; a device can be allowed to advertise on its page. Connections that arrive through a port forward are accepted before your forward rules, and their replies, like those to IPv6 connections from outside the LAN, leave through the WAN when a profile routes through a VPN. Traffic for hostnames StartWRT routes is delivered to StartWRT. DNS over TCP to the router, and DNS update requests, go through StartWRT. The router's mDNS stays off the WAN.
- **Sets Remote Access to Never**, or to the setting a removed install left behind. Never closes SSH sessions to the router's WAN address.
- **Serves LuCI over HTTPS only**; `http://` addresses redirect.
- **Answers port-mapping requests** (PCP, NAT-PMP and UPnP) from LAN devices, refusing each device until you allow automatic port forwarding on its page.
- **May change Wi-Fi channels.** A radio on a channel it may not transmit on under its country moves to automatic channel selection, and one on an automatic channel with a width only radar channels reach is narrowed to 80 MHz.
- **Bridges USB Ethernet adapters and tethered phones** into the LAN when they are plugged in.
- **Recognises devices** by recording each DHCP client's fingerprint and keeping LAN devices' IPv6 addresses for 60 days.
- **Runs its own services**: the stock SmartDNS service is stopped and disabled in favour of StartWRT's; avahi-daemon (mDNS, with dbus) is enabled and started to learn device names, and nlbwmon to count each device's bandwidth; and cron is started at every boot for StartWRT's schedules.

StartWRT re-applies these at every boot, so a later change to the same setting in LuCI is undone.

## What adopt requires

Where the router's layout contradicts one of these, the setup screen lists it as a conflict and adoption changes nothing until you either fix it or confirm the replacement shown. If fw4 automatic includes are disabled or an existing file occupies a StartWRT include path, fix that conflict before adopting.

| Requirement                                                                                   | If you confirm the replacement                                                                                                                                                               |
| --------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| An interface named `lan` (StartWRT manages the LAN by that literal name)                      | The one static interface on a bridge, or else the only static interface, is renamed, carrying its routes and firewall, DHCP and Wi-Fi references. More than one candidate: no automatic fix. |
| A static LAN address (a DHCP-addressed, dumb-AP LAN is not supported)                         | The LAN becomes static `192.168.0.1/24`; devices reconnect and the router moves to `http://192.168.0.1/`.                                                                                    |
| A private (RFC1918) LAN address                                                               | Same: `192.168.0.1/24`.                                                                                                                                                                      |
| A /24 LAN (profiles are /24s inside the LAN's /16)                                            | The netmask becomes `255.255.255.0`; the address is kept.                                                                                                                                    |
| The LAN on `br-lan` or a VLAN of `br-lan`, whose VLAN ID the Admin profile keeps              | A `br-lan` bridge is created over a bare LAN port. Another bridge in use, or the name already taken: no automatic fix.                                                                       |
| Exactly one main dnsmasq instance                                                             | None: one is created with OpenWrt's defaults. Several: the first is kept and the others removed.                                                                                             |
| dnsmasq serving DNS and DHCP on the LAN                                                       | A `port 0` (DNS off), `ignore 1` (pool off) or an incompatible pool `instance` binding is removed. A LAN without a pool gets .100 to .249 with 12-hour leases.                               |
| A firewall zone named `wan` for the WAN                                                       | The zone covering the WAN is renamed `wan`, along with the rules, forwardings and redirects that name it.                                                                                    |
| miniupnpd not running (StartWRT answers UPnP and PCP itself)                                  | miniupnpd is disabled. Devices that opened their own port forwards need **Allow automatic port forwarding** turned on for them in StartWRT.                                                  |
| No firewall rule admitting SSH, HTTP or HTTPS from the WAN                                    | The rule is removed; WAN access to the router then follows StartWRT's Remote Access setting.                                                                                                 |
| A `wan` zone that rejects connections to the router                                           | Its input is set to REJECT, OpenWrt's default.                                                                                                                                               |
| LAN traffic reaching the WAN only through the Admin profile, which governs it with WAN access | Another forwarding or accepting rule from the LAN's zone to `wan` is removed. A default forward policy of ACCEPT becomes REJECT, OpenWrt's default.                                          |

The preview lists any new unrestricted LAN-to-WAN forwarding. StartWRT adds one only when the Admin profile allows unrestricted access through the WAN zone. An Admin profile saved with narrower WAN access, such as one a removed install left behind, gets its own firewall rules and routing instead, and the preview names the access it applies.

The first adopt also asks before overriding settings of your own:

| Your setting                                                                                                                            | If you confirm                                                                                   |
| --------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------ |
| Router advertisement or DHCPv6 options on the LAN (`ra`, `dhcpv6`, `ra_management`) set to something other than the router serving them | They are set to `ra server`, `dhcpv6 server` and `ra_management 1`.                              |
| A DHCP reservation name that is not a hostname, such as `nas.home`                                                                      | The name is cleared; the device keeps its reserved address but no longer resolves by that name.  |
| A DHCP event script (`dhcpscript`) on dnsmasq                                                                                           | Your script is removed; StartWRT installs its own there.                                         |
| A forward rule that blocks forwarded traffic                                                                                            | The rule stays, but no longer applies to connections that arrive through a port forward.         |
| A SmartDNS configuration of your own at `/etc/smartdns/smartdns.conf`                                                                   | StartWRT writes its own there. Yours is saved with the snapshot and put back when you uninstall. |

## Ethernet ports

StartWRT's Ethernet page lists the ports in the LAN bridge, `br-lan`, and the WAN port. On a generic x86 router, OpenWrt puts only `eth0` in that bridge and `eth1` on the WAN, and leaves any other port unconfigured, so StartWRT can't give it a profile. To use another port, add it to the bridge, in LuCI under **Network › Interfaces › Devices** by configuring `br-lan`'s bridge ports, or over SSH, here for `eth2`:

```
uci add_list network.@device[0].ports='eth2'
uci commit network
service network reload
```

On a default setup `network.@device[0]` is `br-lan`; `uci show network | grep "name='br-lan'"` shows which section holds it. The port then appears on the Ethernet page in the Admin profile, and you can assign it another.

Bring the ports in before you create a profile besides Admin. After that, a port added to the bridge carries no traffic until you assign it a profile on the Ethernet page, although the page lists it in Admin. To keep it in Admin, assign it another profile first, then Admin.

## Wi-Fi

Your board's radio definitions are kept, apart from the off switch moved under [Configuration edits](#configuration-edits) and the channel repairs described under [How StartWRT runs the router](#how-startwrt-runs-the-router). Configure the access point (SSID and password) from the StartWRT UI after installing.

## Updating

When Start9's feed has a newer release, **System > Settings > General** shows a "vX.Y.Z released!" accordion with the release notes of every version since yours. Click **Update now** and confirm. The router installs the new package from the feed, and StartWRT restarts; the router itself does not reboot. Once StartWRT is back, the page reloads to the new interface. The update installs only the release you confirmed: if another feed configured on the router also offers StartWRT, it stops without changing anything, and **System > Settings > Activity** says why. StartWRT never offers a firmware update in this install mode: one would flash a different device's image onto your board.

If you installed StartWRT from an APK file, as every 1.6 release required, run the first [install step](#install) once to switch to the signed feed: until then, apk keeps the package you installed from the file, and Settings cannot update it. Keep StartWRT installed while you do this.

Over SSH, the same update is:

```
apk update
apk upgrade startwrt
```

Your configuration is preserved; the adopt step recognizes an already-adopted router and only repairs anything missing. If a requirement above no longer holds, for example because a firewall rule added since admits SSH from the WAN, the repair changes nothing and `startwrt-cli adopt --dry-run` lists the conflict; StartWRT keeps managing the router.

## OpenWrt firmware upgrades

An OpenWrt `sysupgrade` keeps your configuration (the install lists StartWRT's state files in `/etc/sysupgrade.conf`) but **removes installed packages**, StartWRT included — this is how OpenWrt package management works on all squashfs devices. The kept configuration has LuCI listening only on the router itself, behind StartWRT, so until StartWRT is back the router has no web interface, and on an adopted router whose profiles use custom DNS servers, devices get no DNS answers. The upgrade removes Start9's default feed and key with the package, so reinstall over SSH the same way as the [first install](#install). StartWRT picks up your existing settings.

## Uninstall

```
apk del startwrt
```

This stops StartWRT and puts LuCI back on its own ports. DNS goes back to the stock services: StartWRT's SmartDNS service stops, the stock one is re-enabled, a SmartDNS configuration of your own that adoption replaced is put back, and on an adopted router each profile's dnsmasq instance returns to the router's upstream DNS servers. StartWRT's firewall rules and scheduled tasks go with the package, along with any dependency that nothing else on the router needs and the settings it brought with it. Removing a package that was never confirmed (still in guest mode) leaves the router as it was before the install. After adoption, the other configuration changes it made are left in place, along with StartWRT's data in `/etc/startwrt/` (the snapshot in `stock-config/` among it), its bandwidth history, and its certificates and keys, so installing the package again keeps the router's identity and the Root CA your devices trust. That install starts in guest mode: StartWRT asks before taking the router over again.

To return an adopted router to the configuration it had when you confirmed, restore the snapshot after `apk del startwrt` has finished. The manifest records which files existed beforehand, so anything StartWRT created is removed rather than left behind, and the last lines delete the `/etc/sysupgrade.conf` lines the install added, StartWRT's data and bandwidth history, its certificates and keys, and the directories the install created for them:

```
cd /etc/startwrt/stock-config
while read -r name state; do
    case "$state" in
        present) cp "$name" /etc/config/"$name" ;;
        absent)  rm -f /etc/config/"$name" ;;
    esac
done < .manifest
while read -r line; do sed -i "\|^$line\$|d" /etc/sysupgrade.conf; done < .sysupgrade
created=$(cat .created 2>/dev/null)
cd / && rm -rf /etc/startwrt /etc/nlbwmon/data /etc/ssl/certs/startwrt-* /etc/ssl/private/startwrt-*
for dir in $created; do rmdir "$dir" 2>/dev/null; done
reboot
```
