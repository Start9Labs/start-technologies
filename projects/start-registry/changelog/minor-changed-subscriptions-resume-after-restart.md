---
release-notes: true
---

- StartOS servers watching the public index can catch up on recent changes after a registry restart or dropped connection instead of downloading the whole index again. Servers with older cursors or reconnecting after a registry upgrade download a fresh copy.
- A registry shares the encoded full index across reconnecting servers, so a reconnect wave uses far less memory.
- The registry upgrades its database on first start. Older registry releases cannot read the upgraded database.
