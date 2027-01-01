---
release-notes: false
---

- `sdk.host.getBridgeAddress` uses `startos.internal` for its fallback. Installing or removing a dependency at the fallback port leaves the watched address unchanged. For IP-only settings, combine the port with `sdk.getOsIp`.
