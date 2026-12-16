---
release-notes: false
---

- Fixed clients on slow connections being disconnected whenever one large reply, such as a package index, took more than 15 seconds to send. A connection is now dropped only when it stops making progress for 15 seconds.
