---
release-notes: false
---

- Each package version now lists the versions its own migrations can move its data to (`canMigrateTo`), beside the versions it accepts data from.
- A package version's source range is renamed from `sourceVersion` to `canMigrateFrom`, matching the manifest. StartOS before 0.4.3 still receives `sourceVersion`.
