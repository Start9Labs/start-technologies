---
release-notes: false
---

- `sdk.getSystemMetrics` returns the service's own resource use in the Prometheus text format; declare `systemMetrics` to also read host, every service's and UPS metrics. The capability requires StartOS 0.4.3, and packaging rejects outputs that lose it.
