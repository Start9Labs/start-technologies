---
release-notes: false
---

- `SubContainer.tryMountSharedVolume` and `Mounts.mountSharedVolume` accept an optional `idmap`, like dependency mounts, to present shared-volume files as the service's own user, and `idmap` on `mountVolume` and `mountAssets` now works. Both require StartOS 0.4.4.
- `subpath` is optional on every `Mounts` builder method; omitting it mounts the whole resource, as it already did for shared volumes.
