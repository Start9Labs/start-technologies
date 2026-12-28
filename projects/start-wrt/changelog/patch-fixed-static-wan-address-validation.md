---
release-notes: false
---

- `wan ipv4-set` in static mode rejects an address, netmask or gateway that is not a valid IPv4 address. The web forms reject IPv4 addresses with leading zeros.
- The static WAN form saves `/0` as `0.0.0.0` instead of `255.255.255.255`.
