# Threat model — StartWRT

What StartWRT defends against. The positions shared by every product, and the meaning of each section, are in the [root threat model](../../THREAT_MODEL.md).

## Assets

- Control of the router: the web UI and RPC, LuCI, SSH, and root on the device.
- The separation between Security Profiles, and each profile's access to the WAN and to other profiles.
- Per-device permissions: automatic port forwarding, DNS record publishing and router advertisements.
- The names the router's DNS serves, and the traffic it routes, including through a VPN.
- What a main router pushes to its [access points](docs/src/access-points.md): Wi-Fi passwords, profiles, port assignments and the admin password verifier.

## Trusted parties

- **The owner.** The admin password, an enrolled UI key, an SSH key and the console each grant root on the router.
- **The registry the router updates from**, reached over TLS. See Planned.
- **Physical access to the router and its trunk cables.** A device that can send tagged frames on a trunk port can join any profile.
- **The main router, for its access points.** An adopted access point serves exactly what its main router pushes, and takes firmware from the main router's update source.
- **An adopted access point, for its main router's login material.** It stores the main router's password verifier and authorized public keys.

## In scope

- **The Internet.** An Internet client reaches the router's admin surfaces only as the Remote Access setting allows, and reaches LAN devices only through forwards the owner or a permitted device published.
- **A device on another Security Profile.** The profile's LAN-access setting governs direct access to other profiles, and its WAN policy governs Internet access. [Published ports](docs/src/published-ports.md#reaching-a-published-port-from-your-own-network) are public destinations and follow their own reachability rules. A device on one profile must not gain another profile's device permissions by copying a MAC address, and must not read names published only to another profile's network.
- **A device without a permission.** A device not granted automatic port forwarding, DNS publishing or router advertisements must not obtain their effect, other than by impersonating a device on its own profile (see Out of scope). A device that holds a permission uses it for itself only: it forwards ports to its own address and must not take over names or forwards another device owns.
- **Names devices claim for themselves.** A hostname the owner assigned takes priority over a name a device claims through DHCP or mDNS. The router gives a profile's remembered DHCPv4 names precedence over answers from other profiles, over both address families.
- **A malicious website in the owner's browser**, acting against the web UI with the owner's authority.
- **A device on the trunk during adoption.** A router becomes an access point only of a main router that proves it knows the router's sticker Wi-Fi password or adoption code, and a main router adopts only a router that proves the same in return. Neither secret crosses the cable, and each proof binds both management-tunnel keys.
- **An access point that cannot confirm its settings.** An access point starts dark and resumes serving after sustained contact and application of the main router's current settings. It goes dark after about 45 seconds out of contact or behind the announced settings, or on detecting an unreadable format. It serves nothing of a main router that removed it.
- **A device behind an access point.** It gets the same profile separation, device permissions and router-advertisement guard as on the main router. Only the main router can reach an adopted access point's management services, through its management tunnel. Release and re-adoption remove the former main router's login.
- **Network privacy the product promises.** While an outbound VPN's kill switch is on, traffic routed through the VPN does not leave on the WAN when the tunnel is down.

## Out of scope

- **A device reaching an allowed admin surface.** Every profile can reach the web UI, RPC and SSH; [Remote Access](docs/src/settings.md#remote-access) can admit WAN-side clients to those surfaces. Administrator authentication still applies.
- **Devices on the same profile impersonating each other.** A device can spoof another device on its own profile in several ways, including through PCP's same-segment limitations ([ARCHITECTURE.md](ARCHITECTURE.md)) and ARP or neighbour-discovery spoofing. This is a known, accepted flaw. Untrusted devices belong on their own profile.

## Planned

- **Spoofing within a profile.** The threat model widens to cover impersonation between devices on one profile with AGCP.
- **Pinned update signing keys.** OTA update authenticity rests on TLS to the registry. Pinned trusted keys, as StartOS has, are planned.
