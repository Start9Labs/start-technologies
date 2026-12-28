---
release-notes: false
---

- When Ethernet settings recreate the WAN interface, profile routes to the same subnet take priority by default. Firmware upgrades also restore that priority when the WAN route metric is missing. On an OpenWrt package install, upgrading leaves the WAN metric alone. If 1.6.0 recreated your WAN without a metric and a profile uses the same subnet, set the WAN interface's **Use gateway metric** to `10` in LuCI, on the **Advanced Settings** tab.
