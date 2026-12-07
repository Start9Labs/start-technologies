# Architecture

StartWRT is a router operating system built on OpenWrt with a custom Rust backend and Angular web interface. It reimagines the router experience by abstracting raw networking primitives — VLANs, firewall zones, subnets, routing tables — behind the [Security Profile](security-profiles.md) model. The result is enterprise-grade network segmentation that anyone can configure in minutes.

## What StartWRT Adds to OpenWrt

OpenWrt is a powerful open-source router OS, but it exposes raw networking primitives through its LuCI interface. Configuring VLANs, firewall zones, and multi-password Wi-Fi requires understanding how these systems interact at a low level. StartWRT keeps OpenWrt's battle-tested networking stack and adds:

- **Security Profiles** — A single abstraction that replaces manual VLAN, firewall, subnet, and routing configuration. One click creates an isolated network segment with its own DHCP, DNS, firewall rules, and VPN routing.
- **Multi-password Wi-Fi** — One SSID with multiple passwords, each mapping to a different Security Profile. No separate SSIDs, no manual VLAN tagging.
- **VPN chaining** — Route traffic through multiple VPN providers in sequence for multi-jurisdictional privacy.
- **Automatic port forwarding** — Devices you permit open their own port forwards over the standard UPnP and PCP protocols, and several devices or services can share one external port through TLS hostname (SNI) routes. Off by default, granted per device.
- **Modern web interface** — A purpose-built Angular UI that manages the full router configuration without requiring CLI knowledge. The underlying OpenWrt CLI and LuCI remain available for advanced users.
- **OTA updates** — Firmware updates delivered through the web interface.

## How It Works

StartWRT has three components:

- **OpenWrt** — The base operating system. Handles kernel-level networking, Wi-Fi drivers, and package management.
- **Rust backend** — A single binary (`startwrt`) that runs as the RPC server and CLI. It manages all configuration, service reloads, TLS certificates, authentication, and system operations.
- **Angular frontend** — A single-page application embedded in the backend binary. Communicates with the backend over JSON-RPC 2.0.

All persistent configuration lives in UCI files under `/etc/config/` — the same configuration system used by stock OpenWrt, with no separate configuration database. The backend reads and writes these files atomically, so the CLI, LuCI, and the StartWRT web interface all share a single source of truth. (The activity log is stored separately under `/var/lib/startwrt/` and enrolled sign-in keys under `/etc/startwrt/`, outside the UCI config system.)

## Security Profile Internals

When you create a [Security Profile](security-profiles.md), the backend orchestrates changes across multiple UCI config files:

| UCI Config | What Changes                                                      |
| ---------- | ----------------------------------------------------------------- |
| `network`  | New bridge interface, VLAN, and subnet                            |
| `firewall` | New zone with inter-zone forwarding rules (fw4/nftables)          |
| `dhcp`     | New DHCP server for the profile's subnet                          |
| `wireless` | New `wifi-vlan` entries mapping the profile's VLAN to its network |
| `startwrt` | The profile itself: its name, VLAN tag, and settings              |

This is why the web interface never exposes raw VLANs or firewall rules — the profile abstraction handles all of it consistently. StartWRT's firewall is built on fw4/nftables, so any custom firewall rules you add must be written as nftables (fw4) rules.

## Automatic Port Forwarding Internals

The backend runs a PCP server and a UPnP Internet Gateway Device on the LAN side. A request is honored only from a device whose **Allow automatic port forwarding** permission is on — stored on the device's entry in the `dhcp` UCI config as the Security Profile it was granted on — only when it arrives from that profile's network, and only when that profile has WAN Access. Granted forwards are written to the `firewall` UCI config as tagged redirects, so they survive reboots and never collide with manual [Published Ports](published-ports.md) rules; their leases live in memory and the router removes a forward when its lease runs out or its device gives up the address. [Hostname routes](published-ports.md#hostname-routes-shared-ports) are not persisted: the router reads the TLS hostname of each connection on the shared port with an nftables divert and hands the connection to the owning device, and the device re-registers its routes after a restart.

## Network Isolation

Device isolation uses bridge VLAN filtering at Layer 2. Each Security Profile is assigned a unique VLAN ID. Traffic is tagged at the entry point (Ethernet port, Wi-Fi password, or VPN server) and can only reach destinations within the same VLAN unless the firewall explicitly allows inter-zone traffic. On a port set to **Managed switch**, the router accepts frames the switch has already tagged with a profile's VLAN, so each switch port behaves like a router port assigned to that profile; see [Connecting a Managed Switch](managed-switch.md).

## Multi-Password Wi-Fi

StartWRT's multi-password Wi-Fi uses WPA2's identity PSK feature with dynamic VLAN assignment. Each password in the PSK file is associated with a VLAN ID. When a device authenticates, the router matches the password, looks up the VLAN, and places the device on the correct network segment — all transparently.

## Security

- **Admin password** — Stored as a SHA-512 hash in `/etc/shadow`
- **Wi-Fi password** — Printed on the sticker and stored in the router's EEPROM
- **Sign-in** — Logging in creates a key your browser holds but cannot export, and the browser signs every request with it. A sign-in lasts 24 hours from when you log in, or until you log out or the admin password is changed from another device.
- **Rate limiting** — 3 login attempts per 20 seconds
- **SSH** — Public key authentication or password auth (Admin password)
- **TLS** — rustls with a Root CA certificate chain

## TLS and Certificates

Certificate generation is delegated to the StartOS SSL primitives. The trust chain uses a root CA whose CN is "StartWRT Local Root CA" followed by a short random hex token — unique to each freshly-minted CA, so a reflashed router gets a distinct trust anchor rather than colliding with a previously trusted one — and an intermediate CA with CN "StartWRT Local Intermediate CA" (both with Organization "Start9" and Organizational Unit "StartWRT"). Issuance and the certificate store are the StartOS ones too: each HTTPS connection gets a leaf certificate naming only what the client asked for — `router.lan`, `router.local`, the DDNS hostname, or else the router address it connected to — issued on first use and kept in `/etc/startwrt/certs/`. See [Trusting Your Root CA](trust-ca.md) for installation steps.

## IPv6

Each router generates a unique per-device ULA /48 prefix at first boot. This ensures that chained StartWRT routers never collide on the same ULA range.

## Source Code

The StartWRT source code lives in the [start-technologies monorepo](https://github.com/Start9Labs/start-technologies/tree/master/projects/start-wrt), alongside the other Start9 products.

To report bugs or request features, [open an issue](https://github.com/Start9Labs/start-technologies/issues).
