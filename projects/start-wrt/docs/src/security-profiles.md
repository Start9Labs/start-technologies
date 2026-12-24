# Security Profiles

Security Profiles are the core concept in StartWRT. Every device on the network is assigned a Security Profile that governs what it can access — LAN devices, the Internet, DNS servers, VPN tunnels, and time-of-day restrictions. Profiles replace the need to manually configure VLANs, firewall zones, subnets, and routing tables.

## How Profiles Work

Behind the scenes, each Security Profile creates an isolated network environment:

- **VLAN** — Layer 2 isolation so devices on different profiles cannot see each other's traffic
- **Subnet** — A dedicated `/24` IP range with its own DHCP server and gateway
- **Firewall zone** — Rules controlling what the profile can access (LAN, Internet, specific devices)
- **DNS** — Inherited from the system, the outbound VPN, or overridden with custom servers
- **Outbound routing** — Which gateway or VPN chain handles the profile's Internet traffic
- **WAN Blackout** — Optional time-of-day restrictions on Internet access

You do not need to configure any of these individually. When you create a profile, StartWRT sets up all the underlying networking automatically.

With Admin-only management active, devices must be on the Admin profile to open the router's web interface or connect over [SSH](ssh.md). Devices on other profiles still get addresses and DNS from the router and can use [automatic port forwarding](published-ports.md#automatic-port-forwarding) with permission. At the router's public address, they can reach hostname routes and Inbound VPNs; [published ports](published-ports.md#reaching-a-published-port-from-your-own-network) follow their own access rules.

At least one Wi-Fi password or Ethernet port must belong to Admin, so that you always have a way to manage the router. StartWRT refuses a change that would remove the last one, including turning Wi-Fi off when the Admin password is the only way in. An Inbound VPN or a port set to **Managed switch** does not count. If your router has neither when you upgrade to a version with this rule, or when you [install StartWRT on OpenWrt](installing-openwrt.md) with a LAN that reaches every port as a tagged VLAN, every profile can still manage it, and a notice at the top of each page asks you to assign one. The router restricts management once it applies that assignment and reloads the firewall. If the first assignment is a Wi-Fi password saved during a [blackout](wifi-schedules.md), the router waits for the blackout to end.

## How Devices Get Profiles

A device's Security Profile is determined by its **point of entry** — how it connects to the network:

- **Ethernet** — The physical port a device plugs into. Each port maps to a profile. See [Ethernet](ethernet.md).
- **Wi-Fi** — The password a device uses to join the Wi-Fi network. Each password maps to a profile. See [Wi-Fi](wifi.md).
- **Inbound VPN** — The WireGuard server a device connects to remotely. Each VPN server maps to a profile. See [Inbound VPNs](inbound-vpn.md).

One SSID, multiple passwords. One router, multiple isolated networks. The profile abstraction keeps it simple.

## Creating a Profile

1. Navigate to `Security Profiles` and click "Add".

1. Enter a **Name** at the top of the dialog (e.g. "Admin", "Guest", "Children", "Smart Devices"). The Name field sits above three tabs — **LAN**, **WAN / Internet**, and **DNS**.

1. On the **LAN** tab, configure local-network settings:
   - **Subnet** — Set the third octet of the profile's `/24` subnet. The first two octets are shown but locked; for example, a value of `2` creates the subnet `192.168.2.0/24`. They are locked because every profile must stay within the primary [LAN network block](lan.md)'s `/16` for cross-subnet routing to work — changing the LAN network block moves all profiles with it. Each profile must have a unique subnet. The gateway address is always `.1` within the subnet (e.g. `192.168.2.1`). Don't choose a subnet that overlaps your ISP router's LAN subnet or another upstream network. An overlap can make upstream addresses or the dashboard unreachable; a more-specific WAN network can take traffic meant for devices in the profile. `Security Profiles` flags an overlap with the network the WAN is on. See the [FAQ](faq.md#why-does-the-internet-stop-every-few-minutes-while-wi-fi-stays-connected).

   - **Access** — Controls which other profiles this profile can communicate with on the local network:
     - **All** — Full access to devices on all profiles.
     - **Same profile** — Only communicate with devices on this same profile. A [published port](published-ports.md#reaching-a-published-port-from-your-own-network) on another profile stays reachable at the router's public address if this profile has Internet access to that address.
     - **Whitelist** — Select specific profiles from a list.

   - **Auto whitelist new profiles** — A checkbox shown in Whitelist mode. When checked, newly created profiles are automatically added to this profile's whitelist. Useful for admin profiles that should maintain access to all network segments.

1. On the **WAN / Internet** tab, configure Internet access:
   - **Outbound Routing** — Choose how traffic from this profile reaches the Internet. Select **Direct** for direct Internet access, or **VPN** to route all traffic through an outbound VPN. The VPN option cannot be selected if you have no enabled [Outbound VPN](outbound-vpn.md) clients; choosing VPN reveals a picker listing your enabled VPNs (a disabled VPN's tunnel is down, so routing a profile through it would cut that profile off).

   - **Access** — Controls Internet access for devices on this profile:
     - **All** — Unrestricted Internet access.
     - **None** — No Internet access. Devices can only reach LAN resources permitted by the LAN access setting.
     - **Whitelist** — Allow connections only to specific destination IPs or CIDR ranges (e.g. `1.1.1.1, 8.8.8.0/24`). Include the router's public address to let the profile reach [published ports](published-ports.md#reaching-a-published-port-from-your-own-network) on other profiles.
     - **Blacklist** — Block connections to specific destination IPs or CIDR ranges, allow everything else. Blocking the router's public address keeps the profile away from published ports on other profiles.

   - **Blackout Schedule** — A button that opens a schedule dialog for time-of-day Internet restrictions (see [WAN Blackout](#wan-blackout) below). It is disabled when Access is None; any existing windows are retained.

1. On the **DNS** tab, choose **Inherit from system** or **Custom**. Custom lets you specify up to three DNS servers, each with an optional **Secure (DoH)** toggle for DNS-over-HTTPS. When inheriting, the profile uses the system DNS from [WAN Settings](wan.md). A profile routed through a VPN resolves through the tunnel instead, using the VPN's DNS servers if it has any — see [Outbound VPNs](outbound-vpn.md#dns). Custom servers on such a profile are also reached through the tunnel.

1. Click "Save".

## Editing a Profile

1. Navigate to `Security Profiles` and select "Edit" from the profile's actions menu.

1. Modify any settings and click "Save".

> [!WARNING]
> Changing a profile's settings takes effect immediately for all devices currently assigned to that profile.

## Deleting a Profile

1. Navigate to `Security Profiles` and select "Delete" from the profile's actions menu.

1. Confirm the deletion. The confirmation lists the IPv4 reservations and [published ports](published-ports.md) for the profile, which are deleted with it.

> [!WARNING]
> Deleting a profile disconnects all devices assigned to it. Associated points of entry (Wi-Fi passwords, Ethernet port assignments, VPN servers) are automatically removed.

> [!NOTE]
> The primary LAN profile cannot be deleted.

## WAN Blackout

Each profile can optionally restrict Internet access during specific time periods. WAN Blackout defines **block windows** — periods when devices on the profile cannot open new Internet connections. Connections already open when a window starts, such as a stream or a call, continue until they close. Outside of these windows, the profile's normal WAN access rules apply.

WAN Blackout is edited in its own dialog, opened with the **Blackout Schedule** button on the **WAN / Internet** tab of the profile create/edit dialog (see [Creating a Profile](#creating-a-profile)). The dialog has its own Cancel and Save buttons — save it to keep your windows, then save the profile to apply them.

1. The schedule is displayed as a 7-day visual timeline grid, with one column per day of the week (Monday through Sunday).

1. Click "Add" to create a block window:
   - Set the **start** and **end** times. Times use a 12-hour `HH:MM AM/PM` format, with a 15-minute quick-pick dropdown. A window may cross midnight (e.g. 10:00 PM to 6:00 AM). Setting the start time equal to the end time creates a full 24-hour window.
   - Select which **days** of the week the window applies to.
   - Click "Save".

1. Multiple block windows per day are supported.

Overlapping windows are rejected when you save. A schedule that covers the entire week with no gap is also rejected — the system needs at least one boundary to apply and lift the block.

> [!TIP]
> Click a window once to edit it. Removing a window does not ask for confirmation.

> [!NOTE]
> During a block window, devices stay connected to Wi-Fi and can still reach local resources directly, as the profile's LAN access setting allows. Reaching a published port at its public address follows the [published port rules](published-ports.md#reaching-a-published-port-from-your-own-network). To turn off the Wi-Fi radio itself on a schedule, use [Wi-Fi Blackout](wifi-schedules.md).

## Example Profiles

Here is an example of how a household might use Security Profiles:

| Profile             | WAN Access | LAN Access   | DNS                | Outbound Routing  | WAN Blackout      |
| ------------------- | ---------- | ------------ | ------------------ | ----------------- | ----------------- |
| **Admin**           | All        | All          | Inherit            | Mullvad VPN       | —                 |
| **Children**        | All        | Same profile | Custom (filtering) | DNS-filtering VPN | Block 9 PM - 7 AM |
| **Guest**           | All        | Same profile | Inherit            | Proton VPN        | —                 |
| **Smart Devices**   | Whitelist  | Same profile | Inherit            | Direct            | —                 |
| **Shared Services** | None       | Whitelist    | Inherit            | Direct            | —                 |
