---
release-notes: true
---

- WAN Settings DNS, each security profile and each outbound VPN take an ordered list of DNS servers, each over plain DNS, DNS over TLS, DNS over HTTPS or DNSCrypt. Servers of Cloudflare, Google, Quad9, OpenDNS, AdGuard DNS, DNS.SB, Control D, DNS4EU, Mullvad and LibreDNS can be added from a menu and then edited, DNSCrypt servers chosen from DNSCrypt's signed public list, or a server entered by hand, and the router can ask the servers fastest-first, in order or at random.
- DNSCrypt servers can be reached through Anonymized DNSCrypt relays that the router picks or that you choose.
- A profile routed through an outbound VPN that inherits its DNS uses that VPN's servers: by default, those that the VPN's config file names, or Cloudflare's 1.1.1.1 over DNS over TLS. It no longer falls back to the WAN's custom servers or to 1.1.1.1 when they fail.
