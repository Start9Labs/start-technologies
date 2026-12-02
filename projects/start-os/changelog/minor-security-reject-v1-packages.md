---
release-notes: true
---

- Refuse to sideload packages in the legacy v1 s9pk format, whose signature did not protect the package's contents, so a tampered v1 package could pass a trusted-signer check. Services installed before upgrading from StartOS 0.3.5 still migrate. Thanks to [tcp-raw](https://github.com/tcp-raw) for reporting this.
