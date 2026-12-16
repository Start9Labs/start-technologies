---
release-notes: false
---

- Added `--max-concurrent-dumps` (default 16), the most full indexes the registry sends at once. Subscribers that need one beyond that are refused after a short wait and retry later.
