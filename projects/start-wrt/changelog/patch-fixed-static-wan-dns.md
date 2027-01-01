---
release-notes: false
---

- With DNS set to Get from ISP, a static WAN now resolves through its current gateway after its gateway changes or system DNS returns from Custom, and a WAN changed from static to DHCP or PPPoE uses its ISP's DNS servers again. Previously the router and every profile using the system DNS could be left without working DNS. Updating repairs a static WAN left with no DNS servers; saving the WAN IPv4 or DNS settings repairs the other cases.
- With DNS set to Custom, the router no longer starts using its ISP's DNS servers after its WAN port or WAN IPv6 is set up again.
