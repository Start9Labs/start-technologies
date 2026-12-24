---
release-notes: false
---

- Services can remap file ownership on any mount and bind single files from dependencies and from local or attached-drive shared volumes, so services running as different users can share files.
- Fixed services failing to start when a volume or asset mount remaps file ownership.
- Single-file mounts now follow their source when another service or the user replaces the file.
