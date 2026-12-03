---
release-notes: false
---

- `server set-smtp` and `server clear-smtp` are removed. Manage SMTP servers with `smtp list`, `add`, `update`, `rename`, `remove` and `test`, and choose one per service with `smtp assign` and `smtp unassign`.
- Package services that declare `smtp: true`.
