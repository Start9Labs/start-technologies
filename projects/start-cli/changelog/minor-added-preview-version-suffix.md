---
release-notes: false
---

- `start-cli s9pk pack` automatically appends `-pre` to the packed manifest's downstream version when building on a `preview` or `preview/<base>` branch (or when `STARTOS_BUILD_BRANCH` names one in detached CI checkouts).
