---
release-notes: true
---

- **A router running StartWRT firmware can serve as an access point of another StartWRT router with Wi-Fi configured.** It connects to a port set to Delegate on the main router, directly or through a managed switch, and is adopted on the new Access Points page with its sticker Wi-Fi password or an adoption code. Existing Delegate ports keep their tagged profiles when the update adds the backhaul. It then broadcasts the same Wi-Fi with the same passwords and carries the profiles you assign to its ports, while every setting and address comes from the main router, including its password, SSH keys and time zone. Devices behind it show where they connect in the device list. The Access Points page shows their Wi-Fi and Ethernet counts by profile.
- **An access point that loses its main router goes dark.** It starts with Wi-Fi and client ports off after a reboot, and turns them off again after about 45 seconds out of contact with the main router. The main router's Activity log shows reported interruptions and their duration, and records when an access point needs newer firmware to read the main router's settings.
- **Access points update from the main router**, one at a time, on request or after the main router's own update. Each update waits for that access point to serve again before the next starts.
