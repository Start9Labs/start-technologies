---
release-notes: false
---

- `Mounts.mountVolume` takes a `VolumePath`, a `Volume` object plus its subpath, in place of a volume ID: `mountVolume({ volume: sdk.volumes.main, subpath: null, mountpoint, readonly })`. Subcontainer `layers` and `persist` take the same `VolumePath`.
