---
release-notes: false
---

- Device permissions — automatic port forwarding, DNS record publishing and IPv6 router advertisements — apply only on the Security Profile the device was on when you allowed them. A device on another profile can no longer copy an allowed device's MAC address to open, take over or close its port forwards, publish or remove its DNS records, send router advertisements, or redirect its IPv6 published ports.
- Devices on a profile whose WAN Access is None can no longer open automatic port forwards.
- Permissions granted before this update stay on the profile where all of the device's reserved addresses and published ports are, else move to Admin. Turn them on again for a device on another profile.
