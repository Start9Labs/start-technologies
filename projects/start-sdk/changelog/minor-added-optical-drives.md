---
release-notes: true
---

- Declare `devices: ['optical']` in the manifest to let the user grant optical drives to a service, and read the grants with `sdk.getDevices`. Needs a StartOS release that supports it.
