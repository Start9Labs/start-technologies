---
release-notes: true
---

- Re-adding an entry no longer resets what the request leaves out. `os version add` keeps a version's recorded commit and security flag unless `gitHash` or `security` is given. `package add` for an s9pk the version already lists keeps its mirrors and reader keys unless `readers` is given, and refuses an s9pk whose encryption differs from the listed one; remove it with `package remove --sighash` first. `package signer add` keeps an authorized signer's version range unless `versions` is given, and requires `versions` for a new signer.
- `os version add` takes `--security true|false` and `package signer add` takes `--merge true|false`. `info set-trust-signers` needs at least one signer ID; pass `--clear` to propose none.
