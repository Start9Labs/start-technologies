---
release-notes: false
---

- `device set-dns-injection`, `device set-auto-port-forward`, `port-forward set-enabled`, `pinhole set-enabled` and `http-redirect set-enabled` take `--enabled true` or `--enabled false`; leaving it out is an error. Scripts that turned something off by omitting `--enabled` must pass `--enabled false`.
- `subnet set-wan`, `device set-wan`, `subnet set-ipv6`, `port-forward update-label` and `pinhole update-label` take a value or `--clear`; leaving both out is an error. Scripts that cleared a setting by omitting its value must pass `--clear`. Over RPC, these commands require the `wanIp`, `prefix` or `label` key; send `null` to clear it.
- `pinhole add` and `dns add` refuse an entry that already exists. Remove it first to add it with different settings.
- `auth key add` refuses a key that is already enrolled. Remove it with `auth key remove` to enroll it again.
