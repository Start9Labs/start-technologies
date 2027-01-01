---
release-notes: false
---

- Ports delegated to a managed switch now block DHCP and DHCPv6 server replies from other devices, and pass IPv6 router advertisements only from devices with permission, like the router's other ports. A device without permission can no longer hand addresses, routes or DNS servers to devices behind the switch.
