---
release-notes: false
---

- Adding a Security Profile, or moving a profile or the LAN to another subnet, no longer accepts a subnet that overlaps the network that the WAN is on when that network is a `/24` or narrower, which would cut the router off from the upstream network.
