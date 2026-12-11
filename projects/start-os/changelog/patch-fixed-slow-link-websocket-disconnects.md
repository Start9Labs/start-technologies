---
release-notes: true
---

- Fixed the web UI and `start-cli` disconnecting over slow connections, such as a StartTunnel clearnet domain, whenever one large message took more than 15 seconds to send (for example, `start-cli db dump`). A connection is now dropped only when it stops making progress for 15 seconds.
