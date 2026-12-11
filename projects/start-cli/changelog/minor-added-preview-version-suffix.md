---
release-notes: false
---

- `start-cli s9pk pack` stamps the manifest's `version` with the preview label offered by the package bundle (`buildPreviewVersion`) and records the authored version in `dataVersion` when building on a `preview` or `preview/<base>` branch (or when `STARTOS_BUILD_BRANCH` names one in detached CI checkouts). Older bundles keep their authored version.
