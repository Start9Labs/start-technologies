---
release-notes: false
---

- `s9pk pack` fails when an image contains files owned by a user or group ID of 65536 or above, naming the file and ID. Service containers cannot map those IDs, so such files were unusable after install.
