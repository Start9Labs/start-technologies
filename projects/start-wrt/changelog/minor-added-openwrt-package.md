---
release-notes: true
---

- StartWRT can be installed as a package on 64-bit ARM routers running stock OpenWrt (experimental). It keeps the router's LAN address, hostname, timezone, firewall rules, DHCP reservations, SSH and LuCI settings, Wi-Fi and port layout, and moves LuCI to port 8080 behind StartWRT. `startwrt-cli adopt --dry-run` previews every change, the original configuration is saved so it can be restored, and reinstalling after an OpenWrt firmware upgrade keeps your settings.
