---
release-notes: false
---

- Starting a second install or update of a package while one is still running no longer breaks the package or leaves it pointing at a deleted file. A cancelled install's rollback can no longer affect the install that follows it.
- A package whose removal failed returns to installed with an error instead of staying stuck in "removing", and `package uninstall --force` can remove it.
