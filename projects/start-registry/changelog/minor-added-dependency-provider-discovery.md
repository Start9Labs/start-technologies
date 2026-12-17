---
release-notes: false
---

- Registries preserve cross-package compatibility claims and can find compatible dependency providers across package IDs, including older releases. Naming a package in `provides` also matches its own declared compatibility aliases; plain version filters still match each release's own version.
