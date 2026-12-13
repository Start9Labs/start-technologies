---
release-notes: false
---

- Commands and RPC calls that save a whole configuration reject a request that leaves a field out. Scripts calling `ethernet set`, `wifi set`, `wan ipv4-set`, `wan ipv6-set`, `wan mac-set`, `wan dns-set`, `wan ddns-set`, `lan ipv6-set`, `profiles set`, `profiles create`, `published-ports set` or `vpn-client update` must send every stored field: send `null` to clear an optional value (for example `"country": null` in `wifi set`, `"wan_port": null` in `ethernet set`), `[]` for no `dns_override`, and `"trunk"` and `"override_wan_ports"` explicitly. `null` keeps the stored value for a Wi-Fi radio's `width`, the PPPoE `device` of `wan ipv4-set`, the `prefix` of `lan ipv6-set` when SLAAC is enabled, and the `dns` of `vpn-client update`.
- `uci set` still replaces whole files. Include `name` in every section; send `"name": null` for an anonymous section.
- `wan mac-set` with the custom strategy requires a MAC address, and `wan dns-set` with custom DNS requires at least one server.
