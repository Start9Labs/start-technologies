---
release-notes: false
---

- On StartWRT firmware images with a Secure (DoH) custom DNS server, a router that starts with a wrong clock, such as after a power cut, now sets its clock. Previously every DNS lookup failed until the clock was set by hand.
