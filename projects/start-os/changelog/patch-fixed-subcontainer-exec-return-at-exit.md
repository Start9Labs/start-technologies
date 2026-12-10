---
release-notes: false
---

- Service commands run in a subcontainer finish as soon as the command exits, instead of hanging until every background process it started closes its output. Commands can also write to `/dev/stdout` and `/dev/stderr`.
