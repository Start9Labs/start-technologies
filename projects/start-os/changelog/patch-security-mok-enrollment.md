---
release-notes: false
---

- Keep password hashes private during Secure Boot enrollment.
- Avoid password-change errors when the Secure Boot certificate is already enrolled.
- Preserve unrelated pending Secure Boot imports during password refresh, targeted cancellation and failed authentication writes.
- Serialize managed Secure Boot enrollment changes and preserve incomplete DKMS signing identities for repair.
