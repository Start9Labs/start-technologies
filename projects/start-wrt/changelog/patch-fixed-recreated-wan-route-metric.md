---
release-notes: false
---

- A WAN interface recreated by saving Ethernet settings, such as after it was removed in LuCI or set again after having no WAN port, keeps its routes ranked behind overlapping profile networks, as a factory install does.
