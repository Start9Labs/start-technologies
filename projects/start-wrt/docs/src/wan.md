# WAN Settings

The WAN (Wide Area Network) page configures how the router connects to the Internet through your ISP. Most users will not need to change these settings. Navigate to `Internet > WAN Settings`.

## IPv4

Configure the router's IPv4 Internet connection. The default is DHCP, which works for most ISPs.

- **DHCP** — The router obtains an IP address automatically from your ISP. This is the default and most common setting.

- **Static** — Manually configure a fixed IP address assigned by your ISP:
  - **WAN IP** — The static IPv4 address.
  - **Subnet Prefix** — The subnet prefix (e.g. `/24`). The equivalent subnet mask is displayed alongside (e.g. `255.255.255.0`).
  - **Gateway IP** — The default gateway provided by your ISP.

- **PPPoE** — Used by some DSL providers. Enter the credentials provided by your ISP:
  - **Username** — Your ISP account username.
  - **Password** — Your ISP account password.
  - **Device** — (Optional) Select a specific network interface for the PPPoE connection.

## IPv6

Configure IPv6 if your ISP supports it.

- **SLAAC** (default) — Automatic IPv6 configuration. The most common option if your ISP supports IPv6.
- **DHCPv6** — The ISP assigns an IPv6 address via DHCP. Use if SLAAC does not work with your ISP.
- **Static** — Manually configure a fixed IPv6 address, prefix length, and gateway. A **LAN Prefix** field sets the IPv6 prefix delegated to your LAN.
- **6RD** — Tunnels IPv6 over an IPv4 connection. Required by some ISPs that do not provide native IPv6. Configuration fields: IPv6 Prefix, IPv6 Prefix Length, IPv4 Prefix Length, and Border Relay IP (the IPv4 address of the ISP's relay server).
- **Disabled** — No IPv6 on the WAN interface.

For SLAAC and DHCPv6, an optional **IPv6 Prefix** field lets you request a specific prefix length from your ISP for prefix delegation (e.g. `/48`, `/56`, `/64`). Leave empty to let your ISP decide automatically. The request is a hint the ISP may ignore; the size it actually delegated appears as **Delegated Prefix** on the [LAN IPv6](lan.md#ipv6) page.

> [!NOTE]
> IPv6 cannot be set to Disabled while any enabled [Published Ports](published-ports.md) rules use IPv6 — the option is grayed out with a hint. Remove or disable those rules first.

> [!TIP]
> A **6in4** tunnel is another way to reach IPv6 on an ISP that provides none. Unlike 6RD, which your ISP has to offer, a 6in4 tunnel comes from a third-party broker such as Hurricane Electric and works on any connection with a public IPv4 address — but not behind [CGNAT](cgnat.md), which blocks the protocol the tunnel uses. There is no UI for it; the `6in4` package ships in the image and is configured over [SSH](ssh.md) by adding an interface to `/etc/config/network`. The web interface does not manage such an interface — the WAN page shows only the `wan6` interface, and reads IPv6 as **Disabled** if the tunnel replaces it — so keep managing the tunnel over SSH rather than from the IPv6 settings here.

The WAN summary shows an IPv6 status badge indicating whether IPv6 is Enabled or Disabled, along with its mode (SLAAC, DHCPv6, Static, or 6RD).

## DNS

Configure which DNS servers the router uses to resolve domain names.

- **Get from ISP** (default) — Use DNS servers provided automatically by your ISP via DHCP.
- **Custom** — Use your own ordered list of DNS servers.

With **Custom**, choose how the router asks the servers in the list:

- **Fastest** — Ask every enabled server at once and use the first answer.
- **In order** — Ask one server at a time, from the top of the list, moving to the next server when a server fails or its timeout passes.
- **Random** — Ask one server at a time, in a new random order for each query.

**Add DNS server** adds the servers of Cloudflare, Google, Quad9, OpenDNS, AdGuard DNS, DNS.SB, Control D, DNS4EU, Mullvad or LibreDNS, already filled in, with their IPv6 servers after their IPv4 ones unless IPv6 is disabled, or an empty row for a server of your own. Every row can be edited after it is added:

- **Protocol** — **Plain** DNS, **DoT** (DNS over TLS), **DoH** (DNS over HTTPS) or **DNSCrypt**. DoT, DoH and DNSCrypt encrypt each query. Changing the protocol of a provider's server switches it to that provider's server for the new protocol.
- **Certificate name** — The name that a DoT or DoH server's certificate must carry. Left empty, the certificate must carry the server's address, which works for Cloudflare, Google, Quad9 and OpenDNS.
- **Path** — The DoH request path, `/dns-query` when left empty.
- **DNSCrypt server** — For DNSCrypt, a server from DNSCrypt's public list, which the router downloads and checks against the list's signature once a day, or a pasted `sdns://` stamp.
- **Relays** — For DNSCrypt, **Off** asks the server directly; **Automatic** sends each query through a relay from DNSCrypt's relay list, so the server never sees your address; **Chosen** uses only the relays you pick. Not every DNSCrypt server accepts relayed queries.
- **Timeout (ms)** — How long to wait for the server before giving up on it.

Drag a server by its handle to change its place in the list, and switch a server off to keep it in the list without using it. Switching to **Get from ISP** keeps the list for later.

**DNSSEC** sets whether the router checks the signatures of signed domains in the answers from the list's servers:

- **Don't check** (default) — Answers pass through unchecked. Devices that check DNSSEC themselves still get the signatures that they need.
- **Check, don't block** — An answer that fails the check still reaches the device, without the authenticated (AD) flag, and the router logs the failure. Use this mode to see which domains Enforce would block.
- **Enforce** — An answer that fails the check, or that the router can't check, becomes a DNS error, so a device never receives an address that may be forged. A domain whose signatures are broken can't be reached until its owner fixes them.

Domains that aren't signed are never blocked. Checking starts once the router's clock has synchronized, and the first lookup of a signed domain takes a little longer while the router fetches the domain's keys. A server that drops DNSSEC records makes every lookup fail under Enforce, unsigned domains included, because the router can't then prove that a domain is unsigned. Each security profile and outbound VPN that has its own servers has its own DNSSEC setting.

> [!TIP]
> Using privacy-focused DNS providers can improve both privacy and performance compared to your ISP's default DNS servers. Individual [Security Profiles](security-profiles.md) can override these DNS settings with their own Custom DNS configuration.

## MAC Address

Some ISPs bind your Internet connection to a specific MAC address. If you are replacing an existing router, you may need to clone the MAC address of the old router's Internet (WAN) port.

- **Router** (default) — Use the router's built-in MAC address.
- **Custom** — Enter the MAC address of your previous router's Internet port, or of your modem.

> [!NOTE]
> A router has more than one MAC address, and the one printed on its label is often not the Internet port's. Find the Internet port's MAC address in the old router's admin page, usually on its status or Internet page.

> [!NOTE]
> If you do not know whether your ISP requires a specific MAC address, leave this setting at its default. You only need to change it if your Internet connection does not work after switching routers.

## Dynamic DNS

See [Dynamic DNS](ddns.md) for full details on configuring DDNS from this tab.
