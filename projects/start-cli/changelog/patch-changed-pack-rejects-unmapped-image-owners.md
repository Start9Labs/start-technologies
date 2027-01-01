---
release-notes: false
---

- `s9pk pack` and `s9pk edit add-image` reject new images with file owners outside the service container's UID and GID range (0–65535), reporting the offending path and ID before they can cause permission errors after installation.
