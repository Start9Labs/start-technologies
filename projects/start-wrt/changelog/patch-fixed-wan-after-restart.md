---
release-notes: true
---

- Fixes the router sometimes staying offline after a restart or power cut: the router could miss its internet port connecting during startup and never request an address, so it had no internet until it was restarted again.
