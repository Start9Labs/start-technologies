---
release-notes: false
---

- Each subnet has its own DNS records, and a record resolves only for the devices on its subnet. Existing hand-added records are copied to every subnet.
- A device allowed to inject DNS records can change only the records it injected, never a hand-added record or another device's. Turning injection off, changing a device to a Client, or removing it now removes its injected records and stops its IPv6 address from injecting.
- A subnet's DNS resolver no longer answers devices on other subnets.
