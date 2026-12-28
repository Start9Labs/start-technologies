---
release-notes: true
---

- `registry os version add` takes `--security true|false` and `registry package signer add` takes `--merge true|false`; update scripts that pass either flag bare. Leaving `--git-hash` or `--security` out of `os version add` keeps the version's stored values.
- `registry package signer add` requires `--versions` for a signer the package does not authorize yet, and keeps an authorized signer's range when `--versions` is omitted.
- Re-running `registry package add` or `s9pk publish` for an s9pk the registry already lists keeps its mirrors and, without `--reader`, its reader keys. Pass `--clear-readers` to `registry package add` to remove them.
- `registry info set-trust-signers` needs at least one signer ID; pass `--clear` to propose none.
