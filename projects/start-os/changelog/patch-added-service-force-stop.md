---
release-notes: true
---

- **Force stop stalled service shutdowns** during Stop, service restart, backup, update or server restart, then continue the waiting operation. A separate confirmation can skip stuck outgoing update cleanup. The confirmation warns about data loss and inconsistent state. The button appears after 30 seconds by default, configurable with `force-stop-delay-seconds` in `config.yaml`. Also available through `start-cli package force-stop` with the current shutdown deadline; skipping update cleanup requires its own deadline and `--skip-uninit`.
