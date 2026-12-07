---
release-notes: true
---

- Extend an image at runtime with volume layers, each a `VolumePath` (`{ volume: sdk.volumes.main, subpath }`): `persist` keeps a subcontainer's writes in a directory of one of the package's volumes, and `layers` stacks such directories, read-only, over the image of later subcontainers. Packages can install libraries or drivers once and reuse them. The package builds and invalidates its layers, including after restoring a package backup. `layers` and `persist` are part of a daemon's `configHash`. Requires StartOS 0.4.3.
