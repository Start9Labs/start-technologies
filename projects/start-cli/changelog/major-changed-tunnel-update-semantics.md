---
release-notes: false
---

- In `start-cli tunnel`, `device set-dns-injection`, `device set-auto-port-forward`, `port-forward set-enabled`, `pinhole set-enabled` and `http-redirect set-enabled` take `--enabled true` or `--enabled false`; leaving it out is an error.
- In `start-cli tunnel`, `subnet set-wan`, `device set-wan`, `subnet set-ipv6`, `port-forward update-label` and `pinhole update-label` take a value or `--clear`; leaving both out is an error.
- In `start-cli tunnel`, `pinhole add` and `dns add` refuse an entry that already exists.
