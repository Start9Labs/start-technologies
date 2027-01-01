# Devices

The Devices page lists the devices your router knows about, organized into Online (currently connected) and Offline groups. Offline holds devices with a recent DHCP lease and every device you have named, reserved an address for, or granted a permission; other devices drop off once their lease expires or the router restarts. Inbound VPN clients are listed only while connected. Each device is associated with a [Security Profile](security-profiles.md) based on its [point of entry](points-of-entry.md).

Devices appear here even without an active DHCP lease: devices with static IPs, IPv6-only devices, and devices connected through an external switch (learned from the bridge forwarding table) are all listed. Names are resolved on the router from the device's hostname, with mDNS/Bonjour used as a fallback to recover a friendly name. Some devices never share a name at all — Chromebooks deliberately withhold theirs, and many IoT gadgets can't send one; these are labeled by their operating system (recognized from how they request a network address), e.g. `Windows device (3af2b1)`, or by their hardware vendor, e.g. `Apple device (3af2b1)`, falling back to a generic `device-3af2b1` only when nothing identifies them. Assigning your own name always overrides any of these. Other devices can reach a device by its hostname, or by the name you assign, as `<name>.lan` from every network whose Security Profile can reach it. Devices on the asking network take precedence when names match. Names the router remembers from an IPv4 lease keep that priority for both IPv4 and IPv6 answers. A remembered name without a local address stays unresolved on that network.

## Viewing Devices

Navigate to `Network > Devices` to see the device list. A search box above the list filters it as you type. Each entry shows:

- **Name** — The device's hostname or a custom name you have assigned. Click to open the device detail page.
- **Connection** — How the device connects: Ethernet, Wi-Fi 2.4GHz, Wi-Fi 5GHz, or VPN.
- **Security Profile** — The [Security Profile](security-profiles.md) the device is assigned to.
- **MAC address** — The device's unique hardware identifier.
- **IP address** — The device's IPv4 and IPv6 addresses. A client connected through an [Inbound VPN](inbound-vpn.md) is marked with a shield icon and shows the address the VPN assigned it, in the VPN's own subnet unless the VPN's client list marks it "Old address". A lock icon indicates a reserved (static) IPv4 address that the device is using. The IPv6 address is shown only while the device is confirmed to still be using it, so the field is empty for a device that has dropped its IPv6 address or has none.
- **Data and Speed** — Cumulative data usage and real-time upload/download speed for online devices.

## Device Detail Page

Click a device name to open its detail page:

- **Summary** — Displays the device's current status (online/offline), connection type, [Security Profile](security-profiles.md), IPv4 and IPv6 addresses, and real-time upload/download speed.

- **Data Usage** — A chart showing historical upload and download over time. Use the dropdown to select a time period: Last Week (7 days), Last 30 Days, or Last 3 Months (90 days). Usage history survives firmware updates.

- **Name** — Edit the custom display name for this device. If left empty, the device's own hostname is used, or — for a device that advertises none — the label shown in the field. A name may use letters, digits, and hyphens only, up to 63 characters: the router's DHCP server serves it as the device's hostname. Saving shows a brief spinner and a confirmation, then refreshes from the router so the displayed name always matches the saved state.

- **Reserve** — Toggle on to assign a fixed IPv4 address that persists across reboots. A device keeps one reservation for each [Security Profile](security-profiles.md): enter an address within the subnet of the profile the device is on. An address outside it, the subnet's first, last, or router address, or an address reserved for another device cannot be saved. When the device moves to another profile, its reservation stays saved for the old profile and applies again when the device returns; meanwhile the device gets an address from its new profile, where you can reserve another. Reservations for profiles the device is not on are listed under **Inactive reservations**, where you can remove them. Useful for servers, printers, NAS devices, or any device that needs a consistent address. If you change the reserved address, the device picks up the new one the next time it requests an address from the router — reconnecting or rebooting the device usually applies it right away; otherwise it can take up to 12 hours, and the interface reminds you of this when you save. While an enabled [Published Ports](published-ports.md) rule forwards to a reservation, that reservation cannot be turned off or removed. IPv6 addresses cannot be reserved: each device chooses its own IPv6 address (via SLAAC), so the router has no say in it — the IPv6 field is shown for reference only, and IPv6 published-port rules follow the device's current address instead.

- **Allow automatic port forwarding** — Under **Permissions**. Off by default. Toggle on to let this device open and renew its own port forwards using the standard UPnP and PCP protocols. Used by StartOS servers (which configure themselves automatically), game consoles, and similar devices. It stays off on a profile whose **WAN Access** is **None**. While this is off, a note beside the toggle lists the ports the device has recently asked to open. See [Automatic port forwarding](published-ports.md#automatic-port-forwarding).

  Each permission applies only on the [Security Profile](security-profiles.md) the device is on when you turn it on. After the device moves to another profile, its permissions show as off there until you turn them on again, and a device on another profile presenting the same MAC address gains none of them. While the router has seen the device's MAC address on more than one profile in the last few minutes, such as right after the device moves, a permission cannot be turned on.

- **Allow DNS record publishing** — Off by default. Toggle on to let this device publish DNS names into the router — any name outside `.lan`, pointing at any address — so every device on your network can resolve them. Any device that speaks RFC 2136 over TCP (`nsupdate -v`, for example) can publish; a StartOS server does it automatically for its **private domains**. A name is served only to networks whose Security Profile can reach that device. Enabling asks for confirmation; grant it only to a device you trust. While this is off, a note beside the toggle shows when the device has recently tried to publish. Published names appear in a read-only table below the toggle. The device renews or withdraws its own records, a record lapses when the device loses the address it published from, and turning the toggle off removes them immediately. For an [Inbound VPN](inbound-vpn.md#allowing-dns-record-publishing) client, grant the same permission from its VPN's client list.

  Names ending in `.lan` cannot be published; that zone is the router's own. Enable this toggle **before** adding the private domain on the server: while publishing is refused, other devices may cache a "no such domain" answer for a while. See [Private Domains](/start-os/private-domains.html) in the StartOS book for choosing a domain and clearing a cached miss.

- **Allow IPv6 router advertisements** — Off by default. The router drops IPv6 router advertisements that another device sends between its ports and Wi-Fi networks, so a modem or router plugged into a LAN port cannot take over the IPv6 of devices on the router's Wi-Fi. Toggle on for a device that needs to send them, such as a Thread border router (an Apple TV, HomePod, Nest Hub, or Home Assistant), so your phone or controller can reach Thread accessories. An allowed device can give your other devices IPv6 addresses, routes, DNS servers, and a default gateway, so enabling asks for confirmation; grant it only to a device you trust. The router recognizes the device by its MAC address, which another device on the same Security Profile could copy.

- **Forget** — Remove an offline device from the list. Custom name, reserved IP settings, granted permissions, and the device's cached name are lost; any automatic port forwards it holds are closed and any DNS records it published are removed. If the device reconnects, it will appear as a new entry.

> [!TIP]
> Reserve an IPv4 address for any device you plan to use with [Published Ports](published-ports.md). IPv4 port forwarding rules require a stable address to ensure traffic always reaches the correct device (publishing a port reserves one automatically).

> [!NOTE]
> Forgetting a device only removes it from the list. If the device reconnects, it will reappear. To prevent a device from accessing the network, delete the [Wi-Fi password](wifi.md) or [Inbound VPN client](inbound-vpn.md) it uses to connect.
