---
release-notes: true
---

- StartOS servers reconnecting after a registry restart or a dropped connection catch up on recent changes instead of downloading the whole index again. Servers whose last update is older than the registry's retained history, or who connect for the first time after a registry upgrade, download it once.
- A registry sends one shared copy of each full index to every server that needs it at once, instead of building a copy per server, so a wave of reconnecting servers uses far less memory.
