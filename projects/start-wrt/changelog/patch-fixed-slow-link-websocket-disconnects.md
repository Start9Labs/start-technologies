---
release-notes: false
---

- Fixed the web UI disconnecting over slow connections whenever one large message took more than 15 seconds to send. A connection is now dropped only when it stops making progress for 15 seconds.
