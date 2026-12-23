---
release-notes: true
---

- Repeat shared-volume backups update the existing backup on the target, copying only new and changed files instead of the whole volume and no longer needing room for a second full copy. A backup that fails partway can leave that target's copy partly updated. Shared-volume backups and restores have no overall time limit. The next successful backup of a volume also frees space held by copies that interrupted backups left on the target.
