---
release-notes: true
---

- Several devices can now serve the same SNI hostname or shared-port fallback. Connections take turns across them and skip a device that refuses or does not answer. Devices join a hostname automatically only alongside devices on their own subnet.
