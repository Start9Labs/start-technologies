---
release-notes: false
---

- Builds from `preview` and `preview/<base>` branches automatically append `-pre` to the built `.s9pk`'s downstream version across `manifest.version`, migration ranges, and runtime `VersionGraph` state, without editing `startos/versions/current.ts`.
