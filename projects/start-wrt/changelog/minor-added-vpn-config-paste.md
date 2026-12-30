---
release-notes: false
---

- Add VPN takes a pasted WireGuard config as well as a `.conf` file, and the config can be edited before the VPN is added.
- Add VPN warns when a config's `AllowedIPs` would keep profiles routed through the VPN off most of the internet, and offers a checkbox that lets every address be reached through the VPN; unticking it restores the original `AllowedIPs`.
- The Add VPN and Security Profile dialogs are wider on large screens.
