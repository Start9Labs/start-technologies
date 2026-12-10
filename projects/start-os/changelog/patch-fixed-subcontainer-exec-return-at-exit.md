---
release-notes: false
---

- Service commands capturing subcontainer output finish after command exit and delivery of queued output. Detached daemons must redirect their output. Captured commands can reopen `/dev/stdout` and `/dev/stderr`.
