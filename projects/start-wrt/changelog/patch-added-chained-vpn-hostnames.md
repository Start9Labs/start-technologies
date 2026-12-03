---
release-notes: false
---

- **A VPN whose server is named by hostname can connect via another VPN.** The hostname is looked up through the VPN it connects via, using the DNS servers that profiles routed through that VPN use, and its IPv4 address is used when the other VPN can carry it.
- Two VPNs can share a server address even when one connects via another.
