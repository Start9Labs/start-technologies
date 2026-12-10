---
release-notes: false
---

- Starting a second install or update of a package while one is still running no longer breaks the package or leaves it pointing at a deleted file. A cancelled install's rollback can no longer affect the install that follows it.
- A failed graceful uninstall returns the service to installed. If StartOS can’t reload it, the service shows a launch error. `package uninstall --force` can also remove services already stuck in "removing".
