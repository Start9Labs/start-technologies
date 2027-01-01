---
release-notes: false
---

- System DNS, profile DNS overrides and profile WAN access lists now refuse what the web interface refuses: an empty custom DNS list, more than three DNS servers, an empty WAN access list, or an entry that isn't an IP address. Previously `startwrt-cli` saved them. An empty system DNS list stopped DNS for the router and every profile using the system DNS, and a blacklist entry the firewall couldn't read went unblocked.
