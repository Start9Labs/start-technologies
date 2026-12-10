---
release-notes: true
---

- Fixed `SubContainer.exec` hanging, or waiting out its timeout, when the command leaves a background process running. It now returns when the command exits, with the output written up to then. Multibyte characters in captured output are no longer corrupted.
