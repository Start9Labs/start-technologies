---
release-notes: false
---

- `package force-stop` stops a stalled service shutdown using its current deadline and lets the waiting restart, backup or update continue. Skipping stuck outgoing update cleanup requires its separate deadline and `--skip-uninit`. Force stop can cause data loss and does not prompt for confirmation.
