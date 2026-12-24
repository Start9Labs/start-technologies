---
release-notes: true
---

- Keep any number of SMTP servers under System → SMTP Servers and choose one for each service that sends email, with the address each service sends from, on the service's new Email page. The chosen server replaces email settings made inside the service. Test, edit and remove servers from the same table, and see which services use each one. Give each server a unique label; imported servers default to a timestamped label. Amazon SES servers are chosen by region.
- The server-wide SMTP setting becomes the first server in the list, and services keep the SMTP settings they already had when they update, so email keeps working without re-entering anything. SMTP passwords are no longer visible to UI sessions.
- `start-cli smtp` manages SMTP servers and their assignments; `start-cli server set-smtp` and `clear-smtp` are removed.
