---
release-notes: true
---

- Every mount takes the same options: `mountVolume`, `mountAssets`, `mountDependency`, `mountSharedVolume` and `SubContainer.tryMountSharedVolume` accept `mountpoint`, `subpath` (optional), `readonly`, `type` (file, directory or infer) and `idmap`. Asset mounts stay read-only. `idmap` now works on every mount, and dependency mounts and local or attached-drive shared-volume mounts can bind a single file. A file mount follows its source when another service or the user replaces the file.
- Packages built with this SDK require StartOS 0.4.4; `buildManifest` rejects an explicit older `osVersion`.
- `sdk.mountSharedVolume` and the per-kind `MountOptionsVolume`, `MountOptionsAssets`, `MountOptionsPointer` and `MountOptionsShared` types are removed; `MountOptions` describes every mount.
