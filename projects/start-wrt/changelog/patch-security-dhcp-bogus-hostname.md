---
release-notes: false
---

- A device can no longer register the name `wpad` or `localhost`, whether it sends the name with a domain attached, such as `wpad.lan`, or requests an IPv6 address under it. A device on any Security Profile could use this to answer web proxy auto-discovery for devices on other profiles.
- A device's IPv6 name now resolves only on Security Profiles that can reach the device, and only while its lease lasts. A device on another profile can no longer take it over.
- A device can no longer add its address to a name the router answers for itself, such as `router.lan` or a hostname added in LuCI.
