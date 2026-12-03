---
release-notes: false
---

- A device on another network can no longer take a `<name>.lan` name from a device on yours while yours is offline. Each network keeps the names its own devices last used, so a Guest or IoT device that calls itself `nas` does not answer for your NAS while it is switched off. Reported by [tcp-raw](https://github.com/tcp-raw).
