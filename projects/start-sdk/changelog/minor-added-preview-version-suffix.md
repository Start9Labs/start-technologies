---
release-notes: false
---

- `VersionGraph.previewPackageVersion()` and `buildManifest` expose an optional `-pre` preview package label (`buildPreviewVersion`) for plain downstream revisions not explicitly declared in the graph, so `start-cli s9pk pack` can stamp preview `.s9pk`s without changing `startos/versions/current.ts` or conflating preview labels with persisted data versions.
