---
release-notes: true
---

- Fixed DNS failing for every device when Custom DNS points at a DNS server on your own network, such as a Pi-hole. The router no longer sends that server's own lookups back to it.
