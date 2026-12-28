---
release-notes: false
---

- A settings change made through `start-cli` or the API keeps every value it leaves out: the SMTP password, keyboard options, a certificate authority's contact emails, a re-added public domain's certificate authority and a connected registry's name stay as they were unless the request clears them.
- `server.set-nut` requires every key of the configuration, with `null` for an unset value, and `volumes.set-grant`, `net.dns.set-static`, `net.gateway.set-default-outbound` and `package.set-outbound-gateway` require their value key, with `null` to clear it.
- Send `password: null` explicitly to clear a password with `backup.target.cifs.update`. When supplying a `dns` update object to a gateway command, send `servers: null` explicitly to select gateway DNS.
- `auth.key.add` refuses a key that is already enrolled, and `net.vhost.add-passthrough` refuses a hostname and port that already have a passthrough.
