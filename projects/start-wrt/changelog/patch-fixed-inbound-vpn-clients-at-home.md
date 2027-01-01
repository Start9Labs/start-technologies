---
release-notes: true
---

- Inbound VPN clients get addresses from a subnet of the VPN's own rather than the security profile's, so a phone that keeps its VPN on at home no longer loses its connection to the devices on your network. Clients added earlier keep their addresses and are marked "Old address": reissue the configuration of any that uses the VPN at home. The VPN's subnet is shown on its Security Profile and on the Inbound VPNs page.
