---
release-notes: true
---

- Fixed `SubContainer.exec` hanging, or waiting out its timeout, when the command leaves a background process running. It drains queued output at command exit without waiting for background writers to close the streams. Multibyte characters in captured output are no longer corrupted.
