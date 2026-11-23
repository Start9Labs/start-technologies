# Wi-Fi

StartWRT uses a single Wi-Fi network (one SSID) with multiple passwords. Each password maps to a different [Security Profile](security-profiles.md). The password a device uses to connect determines its profile — no manual network selection or VLAN configuration required.

## How It Works

Traditional routers create separate Wi-Fi networks (separate SSIDs) for different access levels. StartWRT takes a different approach: one SSID with multiple WPA2 passwords. When a device connects, the router identifies which password was used and assigns the corresponding Security Profile. This is powered by WPA2's identity PSK feature with dynamic VLAN assignment.

From the user's perspective, everyone connects to the same network name — the password is what determines their access level.

## The Default Password

The Wi-Fi password printed on the sticker on the bottom of your router is the default password. It maps to the default Security Profile (typically "Admin" with full access). This password is set during manufacturing and stored in the router's EEPROM. The EEPROM value is only authoritative on a [factory reset](factory-reset.md), when it is re-read to restore the default password. During normal operation the active password is whatever is in the router's running configuration: you can delete the **Default** entry and create a new one, and that new password is respected regardless of the EEPROM value. It also appears on the `Points of Entry > Wi-Fi > Passwords` page as the **Default** entry (mapped to the Admin profile), where you can reveal or copy it.

> [!NOTE]
> Keep the sticker password safe. On a DIY or unprogrammed board with no EEPROM Wi-Fi password, connect via Ethernet and set one in the web interface. See [Installing StartWRT](installing.md#diy-and-unprogrammed-boards).

## Adding a Wi-Fi Password

1. Navigate to `Points of Entry > Wi-Fi > Passwords`.

1. Click "Add".

1. Configure the password:
   - **Label** — A descriptive name for this password (e.g. "Home", "Guest Network", "Kids").
   - **Password** — Enter a password (8–63 characters) or click "Generate" to create a strong random password.
   - **Security Profile** — Select the [Security Profile](security-profiles.md) this password should map to.

1. Click "Save".

Share this password with the people or devices that should receive that profile. They connect to the same network — the router handles the rest.

## Editing a Wi-Fi Password

Select "Edit" from a password's actions menu to change its label, change the password itself, or move it to a different Security Profile. Changing a password may briefly disconnect all Wi-Fi devices. Devices using the old password must reconnect with the new one. If the password was its profile's last, a confirmation dialog first names any devices using it that have a reserved address or [Published Ports](published-ports.md) rule for that profile. Those are kept, and apply again when the devices are back on that profile.

## Removing a Wi-Fi Password

1. Navigate to `Points of Entry > Wi-Fi > Passwords`.

1. Select "Delete" from the password's actions menu.

> [!WARNING]
> Removing a Wi-Fi password immediately disconnects all devices using it. Those devices will need a different password to reconnect. If it was its profile's last password, the confirmation names any of those devices that have a reserved address or [Published Ports](published-ports.md) rule for that profile. Those are kept, and apply again when the devices are back on that profile.

## Settings

Configure the Wi-Fi radio hardware under `Points of Entry > Wi-Fi > Settings`:

- **Country** — The country whose Wi-Fi regulations the router follows. It determines which channels each band may use and the maximum transmit power. Select the country the router is physically located in; if you move, change it. Until a country is selected the router runs on a conservative worldwide subset — 2.4 GHz channels 1–11 and 5 GHz channels 36–48, at 20 dBm — so setting it is the first thing to do after setup. Changing the country resets both channel selections to Auto and narrows a channel width above 80 MHz to 80 MHz.

- **Enable Wi-Fi** — Global toggle to turn the wireless radio on or off. When disabled, no devices can connect via Wi-Fi.

- **SSID** — The network name that devices see when scanning for Wi-Fi (default: `StartWRT`). All passwords share this single SSID.

- **Broadcast** — Toggle SSID visibility. When off, the network is hidden from device scans and users must manually enter the network name to connect.

- **Frequency Band** — 2.4 GHz, 5 GHz, or Both. 2.4 GHz has better range and wall penetration. 5 GHz offers higher speeds but shorter range. Both enables dual-band operation.

- **Broadcast Separately** — Shown only when Band is "Both". When enabled, the 5 GHz band gets a separate SSID with a `-5G` suffix (e.g. `StartWRT` and `StartWRT-5G`). Useful if you want to control which band a device connects to.

- **Channel** — A dropdown for each selected band. **Auto** (recommended) lets the router select a channel automatically, and the dropdown shows the channel it is on. You can also select a specific channel; the dropdowns list the channels the selected country permits, and a saved channel it does not permit switches to **Auto**. In the United States and its territories, an MT7916 module such as the AsiaRF AW7916-NPD is held to the channels its FCC certification covers: 5 GHz channels 36–48 and 149–165, and no radar-detection channels. **Auto** skips radar-detection (DFS) channels. You can pick one by hand, but the 5 GHz network then takes a minute or more to appear each time the router starts while it listens for radar. Unless a channel list was set outside StartWRT, **Auto** also chooses from 2.4 GHz channels 1–11 and 5 GHz channels 36–161, which nearly every device supports. You can pick another channel the selected country permits by hand, such as 2.4 GHz channels 12–13 or 5 GHz channels 165–177, but a device that does not support it cannot see the network at all.

- **Channel Width** — A dropdown for each selected band, setting how much of the band the network occupies: 20 or 40 MHz on 2.4 GHz, and up to 160 MHz on 5 GHz where the radio supports it. Each lists only the widths the selected channel can use in the selected country; picking a channel that cannot carry the current width switches to the widest one it can. Wider channels are faster but overlap more neighboring networks. On 2.4 GHz, a 40 MHz network starts at 20 MHz instead when a neighboring network overlaps it.

> [!WARNING]
> Changing the SSID disconnects all Wi-Fi clients. You will be prompted to confirm before the change is applied.

> [!TIP]
> For 2.4 GHz, channels 1, 6, and 11 are the only non-overlapping channels. If you experience interference, try one of these.

## Example

| Label   | Password           | Profile       | Who uses it                                                      |
| ------- | ------------------ | ------------- | ---------------------------------------------------------------- |
| Default | _(sticker)_        | Admin         | You — full LAN and Internet access                               |
| Guest   | `Rv3kWpTm8xNqYb5J` | Guest         | Visitors — Internet only, through Proton VPN                     |
| Kids    | `Dn7cXfHs4uEgAw2R` | Children      | Your children — Internet during daytime only, with DNS filtering |
| IoT     | `Ym9pVtKe6jQrZh3F` | Smart Devices | IoT devices — limited Internet, no LAN access                    |
