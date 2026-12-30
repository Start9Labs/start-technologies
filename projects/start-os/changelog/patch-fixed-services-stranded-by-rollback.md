---
release-notes: true
---

- When a service update fails and is rolled back, the running services that use its files now restart, so they no longer keep reading an outdated copy. Before, services such as Core Lightning, electrs and mempool could lose their connection to Bitcoin Core after its update rolled back, until you restarted them.
- A service update no longer fails when StartOS is notifying that service or one that depends on it of a change at the same moment.
