---
release-notes: false
---

- `VersionGraph` resolves implicit `-pre` preview versions to their declared version without running migrations and includes reachable implicit `-pre` previews in `canMigrateFrom`/`canMigrateTo`, so `.s9pk` packages packed on `preview` or `preview/<base>` branches shut down, restart, and upgrade into the final release cleanly (even when `up`/`down` is `IMPOSSIBLE`).
