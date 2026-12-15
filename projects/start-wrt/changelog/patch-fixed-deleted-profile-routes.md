---
release-notes: false
---

- Deleting a Security Profile that routes through a VPN now removes all of its routes. A profile created afterward could otherwise send its IPv6 traffic through the deleted profile's VPN. Updating removes the routes earlier deletions left behind.
