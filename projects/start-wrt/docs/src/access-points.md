# Access Points

One or more StartWRT routers can extend your network as access points: each broadcasts the same Wi-Fi network with the same passwords, and its Ethernet ports carry the profiles you choose for them. Every setting it runs comes from your main router, and its devices get their addresses, DNS and rules from the main router exactly as if they were connected to it directly. Access points run a StartWRT firmware image; the main router can also run StartWRT as a [package on OpenWrt](installing-openwrt.md).

## How It Works

The access point holds no settings of its own. Your Wi-Fi network name and passwords, your Wi-Fi country, your time zone, your router password and SSH keys, which bands are on and whether they broadcast, your Wi-Fi blackout schedule, your profiles and its port assignments are all chosen on the main router and pushed to the access point within seconds of any change. Each of its radios picks the clearest channel it hears on its own. A device keeps its profile and its address as it moves between the main router and an access point, and devices on the same profile find each other across both.

The two routers are joined by one Ethernet cable, from a main-router port set to **Delegate** to the access point's WAN port, either directly or through a [managed switch](managed-switch.md#an-access-point-behind-the-switch). That cable carries every profile, plus an encrypted connection the main router uses to manage the access point.

## Adding an Access Point

1. On the main router, set the Wi-Fi **Country** on the [Wi-Fi](wifi.md) page if you have not already. An access point is adopted only once the country is set, because it follows the same channel rules.
1. Under `Points of Entry > Ethernet`, choose **Delegate** for the port the access point will use, and confirm. If the port was already delegated to a managed switch, the update sets up its backhaul without changing the tagged profiles. If you gave this port an untagged VLAN in OpenWrt, use a different port so that network stays intact.
1. Connect the new router's WAN port to that port, or to a switch port set up as described in [An Access Point Behind the Switch](managed-switch.md#an-access-point-behind-the-switch), and power it on. A new or factory-reset StartWRT router that hears a main router on its WAN port waits to be adopted instead of becoming a main router. Its own setup page says so, and on a board without a sticker Wi-Fi password, it shows an **adoption code**. A router you already use, with its own password, does not wait to be adopted: factory reset it first.
1. On the main router, open `Points of Entry > Access Points`. The router appears under **Waiting to be adopted**, with its model and the MAC address of its LAN ports, so you can tell two waiting routers apart. Click **Adopt**, give it a short name (up to 11 lowercase letters, digits and dashes), and enter the Wi-Fi password printed on its sticker, or the adoption code its setup page shows. The password itself never crosses the cable: the main router first proves it knows the password, and only then does the new router prove the same in return. Five wrong attempts pause adoption for a minute. Someone recording the cable during adoption could still test guesses against what crosses it, so the password is the protection; adopt over cabling you control.

The access point then starts serving your Wi-Fi. Its row shows **In contact**, its management address, the main-router port it is connected through, the bands of its radios and its ports.

An access point has no settings page of its own. It holds a copy of the main router's password verifier and authorized SSH public keys. To reach its command line over [SSH](ssh.md), jump through the main router: `ssh -J root@<main router address> root@<management address>`.

## Assigning Its Ports

Each of the access point's Ethernet ports other than its WAN port appears in the **Ports** column. Choose a profile for each, or **Off**. A device plugged into one gets that profile, as it would on a main-router port. Its WAN port is the cable to the main router and cannot be assigned.

Devices behind an access point appear on the [Devices](devices.md) page under their profile, with where they connect, for example `Wi-Fi 2.4GHz (garage)` or `Ethernet (garage)`.

## When an Access Point Loses Contact

An access point never serves your network on settings it can no longer confirm. If it loses contact with the main router for about 45 seconds, it turns its Wi-Fi off and cuts its own ports, and its row shows **Out of contact**. It also starts with its Wi-Fi off and its ports cut after a restart, and goes dark if it cannot apply a change for about 45 seconds. An access point in contact that is dark for any of these reasons shows **Not serving**. It returns by itself once contact is back and it has caught up with every change made meanwhile. Devices on the main router, and on any managed switch between the two, are not affected.

When it returns to service, the access point reports how long it was not serving and why. It times a reboot from boot and a software restart from when its software started. The main router records the reports it receives in Activity. An access point keeps up to 32 ended interruptions in memory; a restart can clear them before they are reported.

If an access point stays out of contact, check its power and the cable to the main router or switch, and on a switch, that its port is set up as described in [An Access Point Behind the Switch](managed-switch.md#an-access-point-behind-the-switch). If unplugging its power for a few seconds does not bring it back, factory reset it with its reset button and adopt it again under the same name: it takes over its saved port assignments.

## Updating Access Points

An access point running older firmware than the main router keeps working and shows **Update available**. One too old to carry the main router's settings shows **Update required** and stays dark until it is updated. The main router records the reported update requirement in Activity. Click **Update** on its row, or **Update all**. The main router fetches each access point's firmware from its own update source and checks its signature. After sending an update, it waits for that access point to serve again before starting the next.

When you update a main router running a StartWRT firmware image from `System > Settings`, the option **Also update access points afterwards, one at a time** does the same once the main router is back on its new version. On a main router running StartWRT as a package, [update the package](installing-openwrt.md#updating) first, then update its access points here.

## Loops

Run exactly one cable path between any two boxes. An access point's ports are switch ports: cabling one back into the network, for example into a wall jack that runs to the switch feeding it, makes a second path, and the network slows to a crawl or stops within seconds. Unplug the last cable you connected and the network recovers. If the access point hangs from a [managed switch](managed-switch.md) with loop protection on, the switch can cut such a loop at its own port.

## Replacing or Removing an Access Point

To remove an access point, click **Remove** on its row. It stops serving its devices and waits to be adopted again, by this or another main router, with the same sticker password or adoption code. One that is out of contact when you remove it also waits to be adopted again, as soon as a main router can reach it. To use it as a main router instead, or to get a new adoption code, factory reset it.

To replace one, adopt the new router and choose the old one's entry under **Or take over a saved configuration**: the new access point takes over the old one's name and port assignments. Only an access point that is out of contact can be replaced this way. To drop a saved configuration you no longer need, click **Remove** on its row.

## Not Yet Available

These are planned for a later release:

- **Renaming an access point.** For now, its name is set when it is adopted. To change it, remove the access point and adopt it again under the new name, then assign its ports again.
- **Trunk ports on an access point.** Each of an access point's own Ethernet ports carries one profile or none, so a managed switch or a second access point cannot hang from one. Connect those to the main router or to the managed switch that feeds the access point instead.
