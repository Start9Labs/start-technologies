---
release-notes: true
---

- Re-adding an entry no longer resets what the request leaves out. `os version add` keeps a version's recorded commit and security flag unless `gitHash` or `security` is given. `package add` for an s9pk the version already lists keeps its mirrors, replaces reader keys only when `readers` is given, and refuses an s9pk whose encryption differs from the listed one; remove it with `package remove --sighash` first. `package signer add` keeps an authorized signer's version range unless `versions` is given, and requires `versions` for a new signer.
- OS promotion refuses to mix assets from different recorded commits or from recorded and unrecorded builds. To replace a destination build, remove it before promoting.
- `os version add` takes `--security true|false` and `package signer add` takes `--merge true|false`. `info set-trust-signers` needs at least one signer ID; pass `--clear` to propose none.
