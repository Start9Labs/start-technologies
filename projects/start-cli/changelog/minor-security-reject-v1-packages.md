---
release-notes: false
---

- Refuse packages in the legacy v1 s9pk format, whose signature did not protect the package's contents, everywhere except `s9pk convert`. Convert a v1 package you trust with `s9pk convert` before inspecting, editing or sideloading it. Thanks to [tcp-raw](https://github.com/tcp-raw) for reporting this.
