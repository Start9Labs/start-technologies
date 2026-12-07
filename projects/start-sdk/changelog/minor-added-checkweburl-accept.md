---
release-notes: false
---

- `sdk.healthCheck.checkWebUrl` takes an `accept` option that decides which responses count as healthy, such as `r => r.ok` for 2xx only, and a `signal` option that aborts the request.
