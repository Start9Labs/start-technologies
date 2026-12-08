---
release-notes: true
---

- StartWRT can be installed as a package on 64-bit ARM routers running OpenWrt 25.12 or newer (experimental). It takes over the router only once you confirm, either on a setup screen at `http://router.lan/` that lists what it would change and asks you to review again if those settings change, or with `startwrt-cli adopt`. Re-adoption and repair respect the Admin profile’s saved WAN policy. See [Installing on Your Own OpenWrt Router](https://docs.start9.com/start-wrt/installing-openwrt.html).
