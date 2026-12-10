---
release-notes: false
---

- Add VPN takes a pasted WireGuard config as well as a `.conf` file, and the config can be edited before the VPN is added.
- Add VPN warns when a config's `AllowedIPs` would keep profiles routed through the VPN off most of the internet, and offers to route all traffic through the VPN.
