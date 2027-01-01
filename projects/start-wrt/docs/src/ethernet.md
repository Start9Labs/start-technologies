# Ethernet

Each physical Ethernet port on the StartWRT router, and each USB port you plug a USB Ethernet adapter into, maps to a [Security Profile](security-profiles.md). The port a device plugs into determines its profile — no manual configuration is needed on the device itself. An Ethernet port can instead feed a [managed switch](managed-switch.md), which then assigns a profile to each of its own ports.

## How It Works

When a device is plugged into an Ethernet port, the router assigns it to the profile mapped to that port. The device receives an IP address on that profile's subnet and is subject to that profile's firewall rules, VPN routing, and schedule restrictions.

Behind the scenes, StartWRT uses bridge VLAN filtering to isolate traffic between ports. Each profile has its own VLAN, and each port belongs to the VLAN of the profile mapped to it, so devices on different profiles cannot communicate at Layer 2. Traffic between profiles passes through the router's firewall, as each profile's LAN access allows.

## WAN Port

One Ethernet port is designated as the WAN port, which connects to your ISP modem or upstream network. The WAN port is shown with a "WAN" badge in the port list and cannot be assigned a Security Profile.

## Assigning Profiles to Ports

1. Navigate to `Points of Entry > Ethernet`.

1. For each non-WAN port, select the desired Security Profile from the dropdown. For an Ethernet port, the last entry, **Delegate**, hands the choice of profile to a switch connected to that port; see [Connecting a Managed Switch](managed-switch.md).

1. Confirm the change. The confirmation names any devices on the port that have a reserved address or [Published Ports](published-ports.md) rule for the port's old profile. Those are kept, and apply again if the devices return to that profile. Canceling leaves the port unchanged.

> [!NOTE]
> Changes take effect as soon as you confirm. The router briefly disconnects the port, and most devices plugged into it rejoin on the new profile's subnet within seconds. A device behind a switch, or one that ignores the brief disconnect, keeps its old address and usually loses Internet access and its connections to other devices until it reconnects. Unplug and replug its cable, or restart the device or the switch. Otherwise it reconnects on its own within 12 hours.

> [!NOTE]
> If you connect an ordinary (unmanaged) switch to a port, all devices on that switch share the port's Security Profile: StartWRT cannot differentiate between devices beyond its own ports. Those devices still appear individually in the [Devices](devices.md) list — including hosts with static IPs or only IPv6 addresses — because the router learns them from the bridge forwarding table even without a DHCP lease. To give devices behind a switch different profiles, use a [managed switch](managed-switch.md).

## USB Ethernet Adapters

A USB Ethernet adapter in one of the router's USB-A ports adds a LAN port. The port appears in the port list as `usb_eth0`, `usb_eth1`, and so on, the first time a network device is plugged into it, in the Admin profile. Assign it a profile like any Ethernet port.

The profile belongs to the router's USB port, not to the adapter:

- A different adapter in the same USB port gets the same profile.
- The same adapter in a different USB port gets that port's profile.
- An unplugged USB port stays in the list, marked "Not connected", and keeps its profile.
- Each port of a USB hub is a USB port of its own, with its own profile. Moving the hub to another USB port moves its adapters to new USB ports.

To remove a USB port from the list, unplug its adapter and click the trash icon in its row. The icon is greyed out while an adapter is plugged in. The network restarts briefly. The port appears again, in the Admin profile, the next time an adapter is plugged into it.

### When an Adapter Needs a Profile

On PCs and some ARM servers, the router can't always tell which USB port an adapter is plugged into. If the ports it may be plugged into have different profiles, the router keeps the adapter off the network, and devices connected through it get no address, until you choose a profile. A port that isn't in the list yet counts as Admin, the profile it would start in. A banner at the top of every page says so, and [Activity](settings.md#activity) records it.

1. Navigate to `Points of Entry > Ethernet`. The adapter is at the top of the port list, marked "Needs a profile", with the USB ports it may be plugged into.

1. Select its Security Profile from the dropdown and confirm.

The adapter connects within a few seconds, as a new USB port, and the router keeps that profile for the USB port it is plugged into. If the list already had an entry for that port, the new one replaces it, and the network restarts briefly. Until the router recognizes that port, it may ask once more if you replace a USB 3 adapter in it with a USB 2 one, or the reverse.

If the new port still shows "Not connected" after a few seconds, unplug the adapter and plug it back in. A device plugged into the adapter may take a little while to come online. If it stays offline after a minute, unplug its network cable and plug it back in.

If the router recognizes the USB port before you choose, the adapter joins that port, or a new one in the Admin profile if the port was never used. The banner then goes away by itself, as it does when you unplug the adapter. It also goes away if you assign Admin to every port the adapter may be plugged into: the adapter then joins Admin. Unplugging the adapter and plugging it back into the same port does not help the router recognize it. A USB port the adapter may be plugged into can't be removed from the list until you choose.

If all those ports are in the Admin profile, the router doesn't ask. The adapter may then join as a new USB port, so the list can show the same USB port twice. The two entries become one when you next plug an adapter into that port, or restart the router with one plugged in, and the router recognizes the port. If you give the two entries different profiles before then, the router may ask for a profile the next time you plug an adapter in.

If the adapter is your only connection to the router, connect through another Ethernet port or Wi-Fi to choose its profile. Without either, log in as root with a keyboard and screen connected to the router, find the adapter's name under `held_usb_adapters`, and assign its profile, here Admin for `eth2`:

```
startwrt-cli ethernet get
echo '{"adapter":"eth2","profile":{"fullname":"Admin"}}' | startwrt-cli ethernet assign-usb-adapter
```

### Supported Adapters

Adapters with Realtek (RTL8152, RTL8153, RTL8156) or ASIX (AX88179, AX88772) chips work, as do adapters that use the standard USB Ethernet classes (CDC ECM, CDC NCM, RNDIS). The router's USB-C port supplies its power and does not take an adapter. An adapter with a USB-C plug needs a USB-C to USB-A adapter. The WAN port and a managed switch's port must be Ethernet ports.

## Changing the WAN Port

If you need to use a different physical port for your ISP connection:

1. Navigate to `Points of Entry > Ethernet`.

1. Click "Change WAN Port".

1. Select the new port.

1. Confirm the change.

> [!WARNING]
> Changing the WAN port restarts the network and may briefly interrupt your Internet connection. Ensure your modem cable is connected to the new port before confirming.

## Example

| Port | Profile | Use Case                                                                                                |
| ---- | ------- | ------------------------------------------------------------------------------------------------------- |
| eth1 | _(WAN)_ | Connected to ISP modem                                                                                  |
| eth0 | Admin   | The included switch, with a desktop computer and a StartOS server that get full LAN and Internet access |

To put devices behind the included switch on different profiles, choose **Delegate** for eth0 and connect a VLAN-capable switch instead; each of its ports then carries its own profile. See [Connecting a Managed Switch](managed-switch.md).
