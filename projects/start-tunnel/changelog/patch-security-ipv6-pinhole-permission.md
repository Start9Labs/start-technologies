---
release-notes: false
---

- Devices without permission to forward ports automatically can no longer open IPv6 pinholes through PCP. Thanks to tcp-raw for reporting this.
- An IPv6 pinhole that remaps its port no longer also exposes the internal port directly. Thanks to tcp-raw for reporting this.
