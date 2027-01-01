# Threat model — StartTunnel

What StartTunnel defends against. The positions shared by every product, and the meaning of each section, are in the [root threat model](../../THREAT_MODEL.md).

## Assets

- Control of the tunnel: the web UI and RPC, and root on the VPS.
- Each device's WireGuard keys, and the traffic it sends through the tunnel.
- The separation between subnets.
- The DNS records the tunnel serves and the ports it publishes.

## Trusted parties

- **The owner.** The web password, an enrolled key and root on the VPS each grant full control.
- **The VPS and its provider.** The VPS holds every device's private key and preshared key; whoever controls it can impersonate any device and read tunnel traffic, though not TLS that ends at the device.

## In scope

- **The Internet.** An Internet client reaches only WireGuard, the web UI where the owner enabled it, and enabled published ports and redirects. It must not gain control of the tunnel without the owner's credentials.
- **A device on another subnet.** Subnets are isolated from each other. StartTunnel blocks direct connections between subnets; a device reaches another subnet's published ports only as public destinations. It must not resolve or alter another subnet's DNS records.
- **A device reaching the VPS provider.** StartTunnel blocks WireGuard egress to IPv4 link-local destinations and the [provider metadata addresses in its forward rules](../../shared-libs/crates/start-core/src/tunnel/context.rs).
- **A device without a permission.** A device not granted automatic port forwarding or DNS publishing must not obtain their effect, other than by impersonating a device on its own subnet (see Out of scope). A device that holds a permission uses it for itself only: it forwards ports to its own address and must not take over records another device owns.
- **A peer claiming another peer's address inside the tunnel.** WireGuard binds each peer's assigned tunnel addresses to its key.
- **A device's replaced credentials.** A successful rotation revokes that device's former WireGuard and DNS update credentials.
- **A malicious website in the owner's browser**, acting against the web UI with the owner's authority.

## Out of scope

- **Devices on the same subnet impersonating each other.** A subnet is one network, and a device can spoof another device on it, including through PCP's same-segment limitations. This is a known, accepted flaw. Untrusted devices belong on their own subnet.
- **A copy of a device's active configuration.** It holds the device's private key and lets its holder act as that device.
- **Other software on the VPS.** StartTunnel must be the only application on its VPS and owns its firewall.
