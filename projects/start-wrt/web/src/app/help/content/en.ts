// prettier-ignore
/** English help content (source of truth, eager). Route -> markdown. */
export const HELP_EN: Record<string, string> = {
  '/devices': `## Devices

View and manage all devices on your network. Online devices are currently connected, offline devices have connected before but aren't active now.

### Name

The device's hostname or a custom name you've assigned. Click to view details and configure the device.

### Connection

How the device connects to your network (Ethernet, Wi-Fi, or an inbound VPN).

### MAC Address

The unique hardware identifier for the device's network interface.

### IP Address

The device's assigned IPv4 and IPv6 addresses. A client connected through an inbound VPN shows the address the VPN assigned it, in the VPN's own subnet unless the VPN's client list marks it "Old address".

### Data & Speed

Bandwidth usage and current transfer speeds. Useful for identifying heavy network users.`,
  '/devices/device': `## Devices

View device information and configure settings.

### Summary

Displays the device's current status, connection type, security profile, and IP addresses. A lock icon indicates a reserved IPv4 address.

### Data Usage

Shows historical network usage for this device. Use the dropdown to view different time periods. Download is shown in blue, upload in green.

### Name

Assign a custom name to easily identify this device. If left empty, the device's hostname will be used. The placeholder shows what the name will default to.

### Reserved IP

Reserve an IP address to assign a fixed IPv4 address that won't change between reboots. Useful for servers, printers, NAS devices, or anything you need to access by a consistent IP address. IPv6 addresses cannot be reserved: each device chooses its own IPv6 address, so the router has no say in it.

### Permissions

**Allow automatic port forwarding**: Lets this device open and renew its own port forwards via UPnP/PCP (used by StartOS servers, game consoles, and similar). Off by default; active forwards appear on the Published Ports page.

**Allow DNS record publishing**: Lets this device publish DNS names for itself into the router, so every device on your network can resolve them (used by StartOS servers for private domains). Off by default; published names appear below the settings.

**Allow IPv6 router advertisements**: Lets this device announce IPv6 routes to your other devices (needed by Thread border routers such as an Apple TV, HomePod, or Home Assistant). Off by default.

### Forget

Removes an offline device from your device list. Any custom name or reserved IP settings will be lost. If the device reconnects, it will appear as a new device.`,
  '/ethernet': `## Ethernet

Each port puts the devices plugged into it on a security profile, or delegates that choice to a managed switch.

### Port

The physical port: an Ethernet port (e.g., eth0, eth1), or a USB port with a USB Ethernet adapter (e.g., usb_eth0). A USB port appears the first time a network device is plugged into it, and keeps its profile while nothing is plugged in. Each port of a USB hub is a USB port of its own.

**WAN** marks the port that connects to your modem or upstream network. It has no security profile. Only one port can be WAN at a time, and it must be an Ethernet port.

**Not connected** marks a USB port with no adapter plugged in. Remove it with the trash button; it appears again, in the Admin profile, the next time an adapter is plugged into it.

### Security Profile

The security profile that devices plugged into the port join. Changing it briefly disconnects the port, and most of its devices rejoin on the new profile within a few seconds. **Manage Profiles** opens the Profiles page to add or edit profiles.

### Delegate

Hands the choice of profile to a managed switch plugged into the port. The port carries every security profile as a tagged VLAN, and the switch's own settings decide which profile each of its ports belongs to, so anyone who can log in to the switch can reach every profile. Traffic that reaches the port without a VLAN tag gets no access. Not available on USB ports.

A delegated port shows **Managed switch**, and its **VLAN IDs** button lists each profile's VLAN ID. Set up the switch with these IDs.

### Change WAN Port

Moves WAN to a different Ethernet port. This interrupts your internet connection and briefly restarts the network. Connect your modem to the new WAN port before confirming.`,
  '/ethernet/dialog': `## Change WAN Port

Select a new Ethernet port to serve as the WAN (internet) connection. The current WAN port is preselected.

Changing the WAN port immediately interrupts your internet connection and briefly restarts the network. Ensure your modem or upstream network cable is connected to the new port before confirming.`,
  '/inbound': `## Inbound VPNs

VPN servers are software applications that provide secure and encrypted access to internal network resources, allowing clients to create an inbound connection to the network securely over the internet from anywhere in the world.

### Security Profile

Displays the access permissions set for the device. Manages and controls what the device can access on the network via a security profile or schedule.

### Port

The network port on which the VPN server listens for incoming connections.

### Subnet

The /24 the router assigned for this VPN's client addresses, taken from the top of the Network Block. It cannot be changed, since every client's configuration uses it. A VPN created before each VPN had its own subnet is assigned one when its first client is added or reissued.`,
  '/inbound/dialog': `## Inbound VPNs

### Label

A clear and descriptive name for the VPN server, such as "Office VPN Server" or "Home VPN Server," to differentiate it from other VPN connections.

### Endpoint

The IP address or domain name where the VPN server can be reached by clients connecting over the internet.

### Security Profile

The initial set of access rights and restrictions assigned to clients when they connect to the VPN server. Select a previously created profile or schedule, or create a new one. The profile is fixed once the server is created; to move a VPN to another profile, delete it and add a new one.

### Port

The network port on which the VPN server listens for incoming connections. Common port used for WireGuard is 51820.`,
  '/inbound/client': `## Inbound VPNs

Manage client devices for this VPN Server.

### Name

A chosen name to easily identify the purpose of the client device.

### IP Address

The client device's address on the VPN. Devices marked "Old address" were added before the VPN had its own subnet and use an address from the profile's network. Reissue the config of any such device that uses the VPN while at home: until then, it can lose its connection to devices on your network. "Reissue config" moves it to the VPN's subnet; the device then needs its new configuration.

### Routing

Shows the client's traffic routing mode. "All traffic" routes all internet traffic through the VPN tunnel. "LAN only" routes only local network traffic through the tunnel. To change it, delete the client and add it again with the routing you want.`,
  '/inbound/client/dialog-add': `## Inbound VPNs

### Label

A clear and descriptive name for the client device, such as "John's Laptop" or "Office Phone," to differentiate it from other devices.

### IP Address

The client device's address in the VPN's own subnet. The next free address is suggested.

### Public Key

The WireGuard public key for the client device. If left empty, a key pair will be generated automatically. Enter an existing public key if the client device already has one configured.

### Route all traffic through tunnel

When enabled, all of the client's internet traffic is routed through the VPN tunnel. When disabled (the default), only traffic destined for the local network passes through the tunnel and the client uses its own internet connection for everything else.`,
  '/inbound/client/dialog-config': `## Client Configuration

The WireGuard configuration for this client device. Use this to set up the VPN connection on the client.

### File

Displays the configuration as text. Use the copy button to copy it to your clipboard, or the download button to save it as a <code>wireguard.conf</code> file that can be imported directly into the WireGuard app.

### QR

Displays the configuration as a QR code when the router generated the device's private key. Scan it with the WireGuard mobile app to configure the client device without manual entry.`,
  '/inbound/client/dialog-rename': `## Rename Client

### Name

Enter a new name for this VPN client device. Use something descriptive, such as "John's Laptop" or "Office Phone," to easily identify the device in your client list.`,
  '/lan/ipv4': `## LAN – IPv4

### Network Block

The /16 private IP block for your network. Each security profile receives its own /24 subnet within this block, and each inbound VPN one more /24, from the top of the block, for its clients. The block holds up to 256 subnets of 254 devices each.

### Router IP

The router's LAN IP is the gateway of the Admin security profile's subnet. The Network Block sets the first two octets and the Admin profile's Subnet field sets the third. The last octet stays as configured.`,
  '/lan/ipv6': `## LAN – IPv6

### IPv6

When enabled, devices on your network will receive IPv6 addresses via SLAAC (Stateless Address Autoconfiguration). This is the standard method for IPv6 address assignment.

IPv6 allows your devices to be directly reachable from the internet without NAT, which is useful for hosting services or peer-to-peer applications.

### Prefix Length

The prefix length determines the size of your LAN's IPv6 address space. Choose a value from /48 to /64, no shorter than the prefix your ISP delegated. The summary shows that size as **Delegated Prefix** (**None** without a delegation).

For example, on a /56 delegation, you can use /56, /60, or /64 for your LAN; on a /64 delegation, use /64. A /64 prefix is recommended for most home networks.`,
  '/outbound': `## Outbound VPNs

Outbound VPNs route your internet traffic through encrypted tunnels to remote servers, enhancing privacy and security.

### Why use outbound VPNs?

-   Hide your IP address from websites and services
-   Encrypt traffic on untrusted networks
-   Access geo-restricted content
-   Prevent ISP tracking

### VPN Chaining

Route one VPN through another for additional privacy. Your traffic passes through multiple servers, making it harder to trace back to you. Note that chaining increases latency.

### Getting Started

Upload a WireGuard configuration file from your VPN provider (Mullvad, ProtonVPN, IVPN, etc.) to create a new VPN client.`,
  '/outbound/vpn': `## Outbound VPNs

<details><summary>Label</summary> A friendly name to identify this VPN connection. Use something descriptive like "Mullvad Sweden" or "Work VPN". </details> <details><summary>Connects via</summary> How this VPN reaches its own VPN server:<ul><li><b>Internet:</b> Directly over the internet.</li><li><b>Another VPN:</b> Through the other VPN's tunnel, for extra privacy. Your traffic is encrypted multiple times and passes through multiple servers, then leaves for the internet from this VPN's server.</li></ul><b>Note:</b> Chaining VPNs increases latency and may reduce speeds. </details> <details><summary>DNS</summary> The DNS servers that the profiles routed through this VPN use when they inherit their DNS from the system. Their queries always go through the tunnel, and when these servers fail, lookups fail rather than going to other servers.<ul><li>At least one server must be on.</li><li>Removing the last server puts Cloudflare's 1.1.1.1 over DoT in its place, or its IPv6 address 2606:4700:4700::1111 when the tunnel has no IPv4 address.</li><li>The method, the DNSSEC setting and each server's settings work as in WAN Settings › DNS.</li></ul> </details> <details><summary>Connection Path</summary> Shows the encrypted tunnels your traffic travels through on its way to the internet. Each tunnel starts at the router and ends at its VPN server. When this VPN connects through another, its tunnel runs inside the other one: that VPN's server opens the outer tunnel and passes the inner one on to this VPN's server, where your traffic leaves for the internet.</details>`,
  '/outbound/dialog': `## Outbound VPNs

VPN clients create an outbound connection to a VPN server, allowing devices to send and receive data as if they were directly connected to the private network. Masks your IP address, bypasses geographic restrictions, and protects sensitive data on public Wi-Fi networks.

### Label

A clear and descriptive name for the VPN connection, such as "Mullvad Sweden" or "Work VPN," to easily differentiate it from other connections.

### WireGuard config

Paste the WireGuard config from your VPN provider, or drop its **.conf** file into the dialog. You can edit the config before adding the VPN. The config contains the server address, keys, and connection settings needed to establish the tunnel. Most providers (Mullvad, ProtonVPN, IVPN, etc.) offer WireGuard config file downloads from their website or app.

When the config's **AllowedIPs** leave out part of the internet, the dialog warns that profiles routed through this VPN can't reach the rest of the internet. **Allow every address to be reached through this VPN** sets **AllowedIPs** to \`0.0.0.0/0\` and \`::/0\`, keeping only the address families that the tunnel has an address for. Unticking the box restores the original **AllowedIPs**.

### Connects via

How this VPN reaches its own VPN server: directly over the Internet, or through another VPN's tunnel.

### DNS

The DNS servers that the profiles routed through this VPN use when they inherit their DNS from the system. Their queries always go through the tunnel, and when these servers fail, lookups fail rather than going to other servers.

-   The DNS servers that the config file's \`DNS =\` line names fill the list as plain DNS servers. You can edit them, add servers and remove servers, as in WAN Settings › DNS.
-   The method and each server's settings work as in WAN Settings › DNS.
-   **DNSSEC:** Whether the router checks the signatures on the answers from these servers, and what it does when a check fails:

    -   **Don't check:** Answers pass through unchecked. Devices that check DNSSEC themselves still get the signatures that they need.
    -   **Check, don't block:** The router checks each answer. An answer that fails the check still reaches the device, without the mark that says that it was authenticated, and the router writes the failure to its log. Use this mode to find out which domains Enforce would block before you turn Enforce on.
    -   **Enforce:** The router checks each answer and blocks an answer that fails the check or that it can't check, so the device gets an error instead of an address that may be forged. A domain whose signatures are broken can't be reached until its owner fixes them.

    Checking starts once the router's clock has synchronized.
-   When the config file names none, or you remove the last server, Cloudflare's 1.1.1.1 over DoT fills the list, or its IPv6 address 2606:4700:4700::1111 when the tunnel has no IPv4 address.
-   **Add VPN** needs at least one server that is on.`,
  '/profiles': `## Profiles

Security profiles define network segments with isolated permissions. Each profile controls internet access and communication with other profiles on your local network.

### Name

A descriptive name for the security profile, such as "Guest" or "IoT Devices".

### DNS

Which DNS servers devices in this profile use — the system's ("System"), the profile's own custom servers ("Custom"), or, when routing through a VPN, the VPN's ("VPN").

### Outbound

How traffic from this profile reaches the internet — directly ("Direct"), or through one of your VPN clients (shown by name).

### LAN Access

Which other profiles this profile can communicate with on the local network — all of them, only its own, or a chosen whitelist.

### WAN Access

Whether devices in this profile have internet access, optionally restricted by a whitelist or blacklist of IP addresses or CIDR ranges.`,
  '/profiles/dialog': `## Profiles

Security profiles define network segments with isolated permissions. Each profile controls internet access and communication with other profiles on your local network.

### Name

A descriptive name for the security profile, such as "Guest" or "IoT Devices".

### Subnet

The third octet of this profile's IPv4 subnet, shared by its Ethernet and Wi-Fi devices. For example, a value of 2 creates the subnet 192.168.2.0/24. It cannot be another profile's subnet or one reserved for an inbound VPN's clients.

### Inbound VPN subnet

Shown when the profile has an inbound VPN: the /24 its VPN clients get their addresses from. The router assigns it, and it cannot be changed, since every client's configuration uses it.

### LAN Access

Controls which other profiles this profile can communicate with on the local network. Choose "All" for full access, "Same profile" for isolation, or "Whitelist" to select individual profiles.

### Auto whitelist new profiles

When LAN access is set to "Whitelist", enabling this also grants access to any profiles created in the future — useful for admin profiles that should reach all network segments.

### Outbound Routing

Choose how traffic from this profile reaches the internet. Select "Direct" for normal internet access, or "VPN" to route all of the profile's traffic through one of your VPN clients.

### WAN Access

Whether devices in this profile have internet access. Use "Whitelist" or "Blacklist" to restrict access to specific IP addresses or CIDR ranges, or "None" to block the internet entirely.

### Blackout Schedule

Designated times when WAN (internet) access is blocked for devices on this profile. Outside of these windows the profile's normal WAN access rules apply. For example, a "Kids" profile might block WAN access at 7 PM on school nights and 9 PM on weekends, while an "Admin" profile retains full 24/7 access.

This section is disabled when WAN access is set to "None" — the internet is already blocked at all times, so there is nothing to schedule. Any windows you've configured are kept and take effect again if you re-enable WAN access.

### DNS

**Inherit from system** uses the first of these that applies:

-   **A profile that routes directly** uses the system's DNS from WAN Settings › DNS: your ISP's servers, which the WAN gets by DHCP, or the custom servers listed there.
-   **A profile that routes through a VPN** uses the VPN's DNS servers, which are set on the VPN's page under Outbound VPNs. Its queries always go through the tunnel, so they never reach your ISP's servers, and when the VPN's servers fail, lookups fail rather than going to other servers.

**Custom** gives this profile its own list of servers, which it uses instead of the system's and the VPN's. A profile that routes through a VPN reaches them through the tunnel.

-   **Method:** **Fastest** asks every enabled server at once and uses the first answer. **In order** asks one server at a time, from the top of the list, moving to the next server when a server fails or its timeout passes. **Random** asks one server at a time, as In order does, in a new random order for each query.
-   **DNS servers:** Choose **Add DNS server** to add a provider's servers, a DNSCrypt server or a server of your own. Drag a server to change its place in the list, or switch a server off to keep it without using it. Each server's protocol, certificate name, path, relays and timeout work as they do in WAN Settings › DNS.
-   **DNSSEC:** Whether the router checks the signatures of this profile's answers, and what it does when the check fails:

    -   **Don't check:** Answers pass through unchecked. Devices that check DNSSEC themselves still get the signatures that they need.
    -   **Check, don't block:** The router checks each answer. An answer that fails the check still reaches the device, without the mark that says that it was authenticated, and the router writes the failure to its log. Use this mode to find out which domains Enforce would block before you turn Enforce on.
    -   **Enforce:** The router checks each answer and blocks an answer that fails the check or that it can't check, so the device gets an error instead of an address that may be forged. A domain whose signatures are broken can't be reached until its owner fixes them.

    A profile that inherits its DNS from the system uses the DNSSEC setting of the system's list or of its VPN's list.`,
  '/profiles/blackout': `## Profiles – Blackout times

A blackout window blocks WAN (internet) access for all devices on this profile during the specified time period. The profile's normal WAN access rules apply outside of blackout windows.

### Time Window

The start and end times for the blackout period. WAN access will be blocked between these times on the selected days. Set an end time earlier than the start to wrap the window past midnight (e.g. 22:00–06:00), or set the end equal to the start to block the full 24 hours.

### Days

Select which days of the week the blackout window should be active.`,
  '/profiles/schedule': `### Blackout Schedule

Designated times when WAN (internet) access is blocked for devices on this profile. Outside of these windows the profile's normal WAN access rules apply. For example, a "Kids" profile might block WAN access at 7 PM on school nights and 9 PM on weekends, while an "Admin" profile retains full 24/7 access.

Hover/tap a day and click + to add a window, click an existing window to edit or delete it.`,
  '/published-ports': `## Published Ports

### Published Ports

Make selected ports on a device reachable from the internet. Traffic from the internet on the specified port will be forwarded to the selected device.

### Label

A descriptive name to help you identify this rule, such as "Home Assistant" or "Minecraft Server".

### Device

The device you select will be assigned a stable IPv4 address to ensure the port forwarding rule always reaches the intended device. IPv6 addresses are typically stable through SLAAC.

### Port

The port or port range on the device to expose. For example, "443" for a single port or "27015-27030" for a range.

### Protocol

Choose TCP for most services (web, SSH, etc.), UDP for gaming or VoIP, or both if the service requires it.

### Source

Limit who can connect by specifying an IP address or CIDR range. Use "Any" to allow connections from anywhere on the internet.

### Endpoints

The public addresses where this port can be reached. IPv4 endpoints use NAT to forward traffic, while IPv6 opens the firewall directly to the device.`,
  '/published-ports/dialog': `## Published Ports

Make selected ports on a device reachable from the internet. Traffic from the internet on the specified port will be forwarded to the selected device.

### Label

A descriptive name to help you identify this rule, such as "Home Assistant" or "Minecraft Server".

### Device

The device to forward traffic to. The selected device will be assigned a stable IPv4 address to ensure the rule always reaches the intended device.

### Port

The port or port range on the device to expose. For example, "443" for a single port or "27015-27030" for a range.

### Protocol

Choose TCP for most services (web, SSH, etc.), UDP for gaming or VoIP, or both if the service requires it.

### Source

Limit who can connect by specifying an IP address or CIDR range. Use "Any" to allow connections from anywhere on the internet.

### IP Version

Choose which IP versions to publish on. IPv4 uses NAT to forward traffic, while IPv6 opens the firewall directly to the device. Because each device chooses its own IPv6 address, an IPv6 rule follows the device's current address automatically — the router retargets the rule when the device picks a new address or your ISP rotates the IPv6 prefix.

### External Port

The port number visible to the outside world. Use "Same as device" to keep it identical, or specify a different port for external access.`,
  '/wan/ipv4': `## WAN – IPv4

### IP Address

-   **DHCP:** Your ISP automatically assigns an IP address to your router. This is the most common configuration.
-   **PPPoE:** Used by some DSL providers. Requires a username and password from your ISP.
-   **Static:** Manually configure a fixed IP address. Only use if your ISP has assigned you a static IP.`,
  '/wan/ipv6': `## WAN – IPv6

### IP Address

-   **SLAAC:** Automatic IPv6 configuration. The most common option if your ISP supports IPv6.
-   **DHCPv6:** ISP assigns IPv6 address via DHCP. Use if SLAAC doesn't work with your ISP.
-   **Static:** Manually configure a fixed IPv6 address assigned by your ISP.
-   **6RD:** Tunnels IPv6 over an IPv4 connection. Requires configuration details from your ISP.
-   **Disabled:** Disables IPv6 on the WAN interface.

### IPv6 Prefix

For SLAAC and DHCPv6, the prefix specifies the requested prefix length for prefix delegation (e.g., /48, /56, /64). Leave empty to let your ISP decide automatically.

### DNS

DNS (Domain Name System) translates domain names to IP addresses.

-   **Get from ISP:** Use DNS servers provided automatically by your ISP.
-   **Custom:** Specify your own DNS servers. Both IPv4 and IPv6 addresses are supported.`,
  '/wan/mac-address': `## WAN – MAC Address

### MAC Address

The MAC address identifies your router to your ISP. Some ISPs lock service to a specific MAC address.

-   **Router:** Use the router's built-in MAC address.
-   **Custom:** Clone the MAC address of a previous device. Useful if your ISP has locked service to your old router or modem's MAC address.`,
  '/wan/dns': `## WAN – DNS

### DNS

DNS (Domain Name System) translates domain names to IP addresses.

-   **Get from ISP:** Use DNS servers provided automatically by your ISP.
-   **Custom:** Use your own list of DNS servers.

### Method

-   **Fastest:** Ask every enabled server at once and use the first answer.
-   **In order:** Ask one server at a time, from the top of the list, moving to the next server when a server fails or its timeout passes.
-   **Random:** Ask one server at a time, as In order does, in a new random order for each query.

### DNS servers

Choose **Add DNS server** to add the servers of Cloudflare, Google, Quad9, OpenDNS, AdGuard DNS, DNS.SB, Control D, DNS4EU, Mullvad or LibreDNS, or a server of your own. Drag a server to change its place in the list, or switch a server off to keep it without using it.

-   **Protocol:** **Plain** DNS is unencrypted. **DoT** (DNS over TLS) and **DoH** (DNS over HTTPS) encrypt each query, so others on the path can't read or change it. Changing the protocol of a provider's server moves it to that provider's server for the new protocol.
-   **DNSCrypt:** Encrypts and signs each query with the server's own keys. Pick a server from DNSCrypt's signed public list, which ships with the firmware, or paste a server's \`sdns://\` stamp.
-   **Relays:** For a DNSCrypt server, **Off** asks the server directly. **Automatic** sends each query through a relay from DNSCrypt's relay list, so the server never sees your address. **Chosen** uses only the relays you pick. Not every DNSCrypt server accepts relayed queries.
-   **Certificate name:** The name that an encrypted server's certificate must carry. Left empty, the certificate must carry the server's address.
-   **Path:** The DoH request path. Left empty, it is \`/dns-query\`.
-   **Timeout (ms):** How long to wait for the server before giving up on it.

### DNSSEC

DNSSEC lets a domain's owner sign its DNS records, so the router can check that an answer is the one that the owner published. Many domains aren't signed, and their answers are never blocked.

-   **Don't check:** Answers pass through unchecked. Devices that check DNSSEC themselves still get the signatures that they need.
-   **Check, don't block:** The router checks each answer. An answer that fails the check still reaches the device, without the mark that says that it was authenticated, and the router writes the failure to its log. Use this mode to find out which domains Enforce would block before you turn Enforce on.
-   **Enforce:** The router checks each answer and blocks an answer that fails the check or that it can't check, so the device gets an error instead of an address that may be forged. A domain whose signatures are broken can't be reached until its owner fixes them.

Checking starts once the router's clock has synchronized, because signatures are valid only between set dates. Checking also asks the servers for the domain's keys, so the first lookup of a signed domain takes a little longer. A server that drops DNSSEC records makes every lookup fail under Enforce, unsigned domains included, because the router can't then prove that a domain is unsigned. A device that asks for unchecked answers, as DNSSEC allows, gets them in every mode.`,
  '/wan/dynamic-dns': `## WAN – Dynamic DNS

### Dynamic DNS

DDNS maps your changing IP address to a fixed domain name, allowing you to access your network remotely without knowing your current IP.

Requires an account with a supported provider. Enter the credentials and hostname from your DDNS provider.`,
  '/settings/activity': `## Settings – Activity

View recent login attempts and security events. Monitor for suspicious activity and remove old entries as needed.`,
  '/settings/advanced': `## Settings – Logs

Advanced options for power users. LuCI provides direct access to OpenWRT configuration. Support diagnostics help troubleshoot issues. Factory reset restores default settings.`,
  '/settings/backup': `## Settings – Backup

### Create Backup

Download a backup of all router settings, including security profiles, WiFi configuration, SSL certificates, and system preferences. The backup is encrypted with your admin password. Store the backup file in a safe location.

### Restore Backup

Upload a previously created backup file to restore all settings. Enter the admin password in effect when the backup was created. The router will reboot after restoring and all current settings will be overwritten.`,
  '/settings/general': `## Settings – General

<details><summary>Preferences</summary> General preferences for the router's user interface and behavior.<h3>Theme</h3>Choose from dark or light theme, or keep your system settings applied to the UI.<h3>Language</h3>Configure the preferred language for the user interface of the router. This setting affects the language displayed for all menus, options, and other text elements within the router's web interface.<h3>Timezone</h3>Set the local timezone for the router. This affects scheduled events such as WAN blackout windows and WiFi blackout schedules. </details> <details><summary>Remote Access</summary> Enables remote access to manage the router's settings and configurations from outside the local network.<ul><li><b>When behind NAT</b> (Network Address Translation): Allows remote access only when the router is part of a private network using NAT. NAT is commonly used in home and small business networks where multiple devices share a single public IP address.</li><li><b>Never:</b> Completely disables remote access. Suitable for environments where security is paramount, such as in highly sensitive or isolated networks.</li><li><b>Always:</b> Enables remote access at all times. Ideal for environments where continuous remote management is necessary, such as in a business network where IT administrators need to maintain constant access to the router for monitoring and updates.</li></ul></details><details><summary>Security</summary> Download your Root CA certificate to trust HTTPS connections from additional devices. Installing this certificate allows browsers and apps to verify the router's identity without security warnings. </details> <details><summary>Updates</summary> When an update is available, a banner will appear at the top of this page. You can view release notes before updating. The router will experience brief downtime during the update process.</details>`,
  '/settings/logs': `## Settings – Logs

Logs record system events and help diagnose issues. Useful for troubleshooting and support inquiries.`,
  '/settings/password': `## Settings – Password

Changes the administrator password for the router. Enhances security by protecting router settings, preventing unauthorized access. Set a strong, unique password.`,
  '/settings/ssh-keys': `## Settings – SSH Keys

SSH keys allow secure, passwordless authentication to your router. Add public keys for users who need SSH access.`,
  '/settings/ssh-keys/dialog': `## Settings – SSH Keys

SSH keys allow secure, passwordless authentication to your router. Add the public key for a user who needs SSH access.

### Public Key

Paste the full public key string, including the algorithm prefix and key data. Supported formats include ssh-ed25519, ssh-rsa, and ecdsa-sha2-nistp256/384/521.`,
  '/wifi/blackout-schedule': `## Wi-Fi – Blackout Schedule

Specifies designated times when WiFi will be disabled, preventing any devices from connecting to it. This feature is often used to restrict internet access during specific periods for various purposes, such as reducing distractions, enforcing bedtime routines, or enhancing network security during off-hours.

Hover/tap a day and click + to add a window, click an existing window to edit or delete it.`,
  '/wifi/blackout-schedule/dialog': `## Wi-Fi – Blackout Schedule

A blackout window disables WiFi during the specified time period, preventing any devices from connecting. Useful for reducing distractions, enforcing bedtime routines, or enhancing network security during off-hours.

### Time Window

The start and end times for the blackout period. WiFi will be disabled between these times on the selected days. End time must be later than start time.

### Days

Select which days of the week the blackout window should be active.`,
  '/wifi/passwords': `## Wi-Fi – Passwords

Manage wireless network passwords. Every password joins the same Wi-Fi network, named under Wi-Fi › Settings. The password a device connects with decides its security profile.

### Security Profile

Controls what the connected device can access on the network. Assign a security profile to limit or grant access to specific resources.`,
  '/wifi/passwords/dialog': `## Wi-Fi – Passwords

Every password joins the same Wi-Fi network, named under Wi-Fi › Settings. The password a device connects with decides its security profile.

### Label

A descriptive name for this password, such as "Home" or "Guest Network". It appears only in this interface; devices never see it.

### Password

The password devices will use to connect. Must be at least 8 characters. Use the generate button to create a strong random password. Changing a password may briefly disconnect all Wi-Fi devices. Devices using the old password must reconnect with the new one.

### Security Profile

Controls what the connected device can access on the network. Assign a security profile to limit or grant access to specific resources.`,
  '/wifi/settings': `## Wi-Fi – Settings

### Country

The country whose Wi-Fi regulations the router follows. It decides which channels each band may use and how much transmit power is allowed. Until a country is selected, the router runs on a conservative worldwide subset: 2.4 GHz channels 1–11 and 5 GHz channels 36–48 at reduced power. Changing the country resets the channel selections to Auto and narrows a channel width above 80 MHz to 80 MHz. Choose the country the router is physically located in.

### Enable Wi-Fi

Turn the wireless radio on or off. When disabled, no devices can connect via Wi-Fi.

### SSID

The SSID (Service Set Identifier) is the name of your WiFi network. It identifies your network to devices, allowing them to find and connect to the network.

### Broadcast

Broadcasting the SSID makes the network discoverable by devices looking for wireless connections. Disabling broadcast hides the network from casual users, adding a layer of security.

### Frequency Band

The frequency band your WiFi operates on. 2.4 GHz offers better range, while 5 GHz offers higher speeds. Choose "Both" to enable dual-band operation.

### Broadcast Separately

When using both frequency bands, this option creates separate SSIDs for 2.4 GHz and 5 GHz (e.g. "MyNetwork" and "MyNetwork-5G"). Useful if you want to explicitly control which band a device connects to.

### Channels

Specific channels within each frequency band. Select "Auto" for the router to choose the best channel, or pick a specific channel to avoid interference from neighboring networks. "Auto" skips radar-detection (DFS) channels. You can pick one by hand, but the 5 GHz network then takes a minute or more to appear each time the router starts while it listens for radar.

### Channel Width

How much of the band each network occupies. Wider channels are faster but overlap more neighboring networks and reach slightly less far. Each dropdown lists the widths the selected channel can use in the selected country. On 2.4 GHz, a 40 MHz network starts at 20 MHz instead when a neighboring network overlaps it.`,
}

export default HELP_EN
