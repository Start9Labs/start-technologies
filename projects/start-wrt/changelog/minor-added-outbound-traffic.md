---
release-notes: true
---

- Choose what carries the router's own Internet traffic, such as update checks: your WAN or an outbound VPN, for both the DNS lookup and the connection. Profiles set to **Use system gateway** follow it, and any profile can have a gateway of its own. See [Outbound Traffic](https://docs.start9.com/start-wrt/outbound-traffic.html).
- Profiles that were set to **Direct** now use the system gateway, which starts as the WAN. Select **WAN** on a profile to keep it there after moving the router to a VPN.
- An outbound VPN can no longer be disabled or deleted while the router or a profile uses it. Previously those profiles moved to the WAN.
