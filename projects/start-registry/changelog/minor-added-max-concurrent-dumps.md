---
release-notes: false
---

- Added `--max-concurrent-dumps` (default 16) to protect the registry during reconnect waves. Subscribers that need a full index outside `/index/os` wait briefly for a permit; when none is available, the registry asks them to retry later.
