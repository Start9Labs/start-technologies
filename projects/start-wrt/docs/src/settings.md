# Settings

The Settings page contains system preferences, account management, and advanced tools. Navigate to `System > Settings`. The page is organized into tabs: General, Password, SSH Keys, Activity, Logs, Backup, and Advanced.

## General

### Updates

When a firmware update is available, a "vX.Y.Z released!" panel appears at the top of the General page. Expand it to view release notes before updating. See [Updating](updating.md) for the full update procedure.

### Preferences

- **Theme** — System, Dark, or Light. System follows your browser or OS preference.
- **Language** — A dropdown for the web interface language. Available languages are English, Spanish, German, French, and Polish (English is the fallback). The choice is saved per-router (server-side) — there is no automatic browser-language detection.
- **Timezone** — A searchable combo box populated from the device, listing hundreds of IANA time zones (e.g. labelled like "(GMT-6) America/Denver"). It's auto-detected from your browser during [initial setup](initial-setup.md) (falling back to UTC if detection fails). Changing the timezone restarts the schedule engine so that [WAN Blackout](security-profiles.md#wan-blackout) and [Wi-Fi Blackout](wifi-schedules.md) windows fire at the correct local time. It also sets the time zone of log timestamps. Activity timestamps are shown in your browser's time zone.

Theme and Language changes are previewed immediately when you select them, and saved when you click "Save". If you leave the page without saving, the preview reverts to your saved settings.

### Remote Access

Controls whether the web interface (and SSH) accepts connections arriving on the WAN port — ports 80, 443, and 22. Devices on the Admin [Security Profile](security-profiles.md) can always reach the web interface at `router.lan`, whatever this is set to. Devices on other profiles cannot reach it from inside your network.

**To manage your router when you are away from home, use an [Inbound VPN](inbound-vpn.md)** on the Admin profile — this works regardless of the Remote Access setting. VPN clients join your network as local devices with the access granted by the VPN server's Security Profile, so once connected you browse to the web interface exactly as you would at home. No port forwards or address whitelists on the router are needed. If your router sits behind another router, forward the VPN's WireGuard port on that upstream router; if your ISP uses [CGNAT](cgnat.md), inbound connections cannot reach your router at all — consider [StartTunnel](/start-tunnel/) as a gateway.

The options control direct WAN-side access only:

- **Never** (default) — No WAN-side access at all, even from an upstream private network. The web interface is reachable only from the Admin profile (including through an Inbound VPN on that profile).
- **When behind NAT** — WAN-side connections are accepted only from private source addresses (RFC 1918 for IPv4, ULA for IPv6), and only while the router's own WAN address is itself private. This is for routers that sit behind another router (e.g. an ISP box): devices on that upstream network can reach the web interface. From the public Internet, the web interface is never reachable in this mode — even if a public, globally routable address later appears on the WAN. Anyone on that upstream network can reach the router's sign-in, so choose it only if you trust every device there.
- **Always** — WAN-side connections are accepted from any address. With a public IP, the web interface is reachable from anywhere on the Internet via the WAN IP or a [Dynamic DNS](ddns.md) domain.

Changing the setting ends any open WAN-side SSH session from an address the new setting does not accept. Sessions from addresses it still accepts stay open.

> [!WARNING]
> Selecting "Always" exposes your router's admin interface to the public Internet. Only use this if you understand the security implications and have a strong admin password.

> [!NOTE]
> While Remote Access accepts WAN connections — "Always", or "When behind NAT" while the router's WAN address is private — the ports it uses are protected from [Published Ports](published-ports.md): publishing 80, 443, or 22 to a device asks for confirmation first, and a device's [automatic port forwarding](published-ports.md#automatic-port-forwarding) request for them is refused. [Hostname routes](published-ports.md#hostname-routes-shared-ports) are the exception — they share port 443 with Remote Access. A matching hostname reaches its device; Remote Access governs which unmatched WAN-side connections reach the web interface.

> [!NOTE]
> While port 443 is published to a device — by a [Published Port](published-ports.md) or a device's [hostname routes](published-ports.md#hostname-routes-shared-ports) — and port 80 is not, plain `http://` to the router's WAN address is answered with a redirect to `https://` instead of the web interface, under every option above, "Never" included. See [Reaching a Published Port from Your Own Network](published-ports.md#reaching-a-published-port-from-your-own-network).

### Security

- **Download Root CA** — Download the router's Root CA: a configuration profile on iPhone and iPad, `startwrt-ca.crt` elsewhere. See [Trusting Your Root CA](trust-ca.md) for installation instructions.

### About

The General page shows an About block with the firmware **Version** and a **Build** identifier — the first 12 characters of the firmware's git hash (hover to see the full hash). These are useful when filing bug reports.

## Password

Change your admin password. The admin password protects the web interface and is separate from the Wi-Fi password.

1. Navigate to `System > Settings > Password`.

1. Enter your current password.

1. Enter and confirm your new password (minimum 12 characters).

1. Click "Save".

Saving signs out every other browser and `startwrt-cli` login. The browser you saved from stays signed in.

## SSH Keys

Manage the public keys authorized to access your router's command line over SSH. See [SSH Access](ssh.md) for adding keys and connecting.

## Activity

View a log of administrative actions taken through the web interface, along with sign-ins, SSH sessions, and each time the router starts. Each entry shows:

- **Status icon** — Green check for successful actions, red X for failures.
- **Timestamp** — When the action occurred.
- **Summary** — A description of the action performed.
- **Error details** — If the action failed, the error message is shown below the summary.

Individual entries can be deleted, or click "Clear All" to remove the entire log. The list is paginated with 10 entries per page.

## Logs

View real-time system logs streamed from the router via WebSocket. Useful for diagnosing network issues, monitoring VPN connections, or verifying firewall behavior.

Navigate to `System > Settings > Logs` to open the live log viewer. You can download the full log as a text file or scroll to the bottom to follow new entries in real time.

## Backup

Download a backup of your router's configuration, or restore from a previously downloaded one. See [Backups](backups.md) for the full procedure.

## Advanced

The Advanced tab contains power-user tools:

- **Launch LuCI Interface** — Opens the underlying OpenWrt LuCI admin panel in a new tab for direct access to low-level configuration. If a change made in LuCI or by hand is one StartWRT cannot show or keep, each page it affects lists the change, with a link to LuCI, in place of its settings. A change StartWRT reads but does not manage, such as a second address on the LAN, is noted above the page's settings.
- **Download Support Diagnostics** — Generates and downloads a diagnostic bundle for troubleshooting with Start9 support. Passwords and keys are removed, and MAC addresses, public IP addresses, names and domains are replaced with placeholders.
- **Factory Reset** — Erases all settings (excluding the sticker Wi-Fi password) and reboots the router. See [Factory Reset](factory-reset.md) for details.

> [!WARNING]
> Factory reset is irreversible. Create a [backup](backups.md) first if you want to preserve your configuration.
