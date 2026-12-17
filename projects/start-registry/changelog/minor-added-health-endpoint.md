---
release-notes: false
---

- Added `GET /health`, reporting subscription, dump and memory figures. It answers 503 for five minutes after the registry refuses a subscriber a full index, so an uptime monitor can alert on overload.
- The shipped service unit allows 65536 open files.
