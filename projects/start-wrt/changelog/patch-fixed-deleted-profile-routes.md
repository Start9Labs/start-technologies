---
release-notes: false
---

- Deleting a Security Profile that routes through a VPN now removes all of its routes. A profile created afterward could otherwise send its IPv6 traffic through the deleted profile's VPN. Updating removes the routes earlier deletions left behind.
- StartWRT leaves your existing network settings intact and reports an error if a VPN route needs a name already used by an unrelated setting.
