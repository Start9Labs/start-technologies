# Installing on Your Own OpenWrt Router

StartWRT can be installed as a package on a router already running stock upstream OpenWrt, instead of flashing a Start9 firmware image. This brings StartWRT to any ARM (aarch64) router that OpenWrt supports — the board support comes from your OpenWrt firmware; StartWRT arrives as an `apk` package on top of it.

> [!WARNING]
> This install method is **experimental** and currently intended for testing. Installing the package hands management of the router to StartWRT: it applies StartWRT's configuration defaults and **moves the LAN to `192.168.0.1`**. Your board's port and bridge layout, Wi-Fi radio definitions, and WAN settings are preserved.

## Requirements

- A router running **stock upstream OpenWrt 25.12 or newer** (the `apk` package manager — older opkg-based releases are not supported)
- An **aarch64** (64-bit ARM) device — for example anything on OpenWrt's `mediatek/filogic` target, such as the GL.iNet Flint 2
- SSH access to the router, and the `startwrt-…_aarch64_cortex-a53.apk` package file from Start9

## Install

1.  Copy the package to the router and install it:

        scp startwrt-*.apk root@192.168.1.1:/tmp/
        ssh root@192.168.1.1 apk add --allow-untrusted /tmp/startwrt-*.apk

    Dependencies (SmartDNS, WireGuard, and others) are installed automatically from your router's normal OpenWrt package feeds, so the router needs internet access during the install. `--allow-untrusted` is required because test builds are not signed by a key your router already trusts.

1.  The install runs `startwrt-cli adopt` automatically. This applies StartWRT's DHCP, DNS, firewall, and system defaults, keeps your board's network layout, and moves the LAN to `192.168.0.1` — **your SSH session and browser will need to reconnect to the new address.**

1.  Open `http://192.168.0.1` and log in with the router's **root password** (the one you set on OpenWrt). There is no separate setup wizard in this install mode.

## Wi-Fi

Your board's radio definitions are left untouched. Configure the access point (SSID and password) from the StartWRT UI after installing — StartWRT does not enable an unsecured AP on its own.

## Updating

Registry-based OTA updates do not apply in this install mode — the [Updating](updating.md) flow is for Start9 firmware images. To update, install the newer package the same way:

    apk add --allow-untrusted /tmp/startwrt-<new version>.apk

Your configuration is preserved; the adopt step recognizes an already-adopted router and leaves your settings alone.

## OpenWrt firmware upgrades

An OpenWrt `sysupgrade` keeps your configuration (StartWRT registers its state files with the config backup) but **removes installed packages**, StartWRT included — this is how OpenWrt package management works on all squashfs devices. After upgrading OpenWrt firmware, reinstall the StartWRT package; your settings are picked up as-is.

## Uninstall

    apk del startwrt

This stops StartWRT and hands DNS back to the stock services. Configuration changes StartWRT made (including the LAN address) are left in place — adjust them in LuCI or `/etc/config` as you see fit.
