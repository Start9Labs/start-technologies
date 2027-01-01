---
release-notes: false
---

- `Manifest.dataVersion` records the authored data version for preview-stamped `.s9pk` artifacts (`-pre`), and StartOS lifecycle shutdown, migration handoffs, registry update targeting, and marketplace migration checks use it so preview builds shut down cleanly and upgrade into the final release without re-running migrations or confusing authored prereleases.
