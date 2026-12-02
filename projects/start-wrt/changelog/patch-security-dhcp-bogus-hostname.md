---
release-notes: false
---

- A device can no longer register the name `wpad` or `localhost` by sending it with a domain attached, such as `wpad.lan`. A device on any Security Profile could use this to answer web proxy auto-discovery for devices on every profile that can reach it.
