---
release-notes: false
---

- Password changes continue after client disconnection, preserve concurrent server-name changes and recover interrupted SSH/console synchronization after account commit.
- Ordinary logins avoid repeated password verification when shadow credentials are already synchronized. Failed console recovery remains retryable without preventing startup or login, and recovery preserves unrelated accounts from a replacement installation.
