# Devices

Every device on a StartTunnel subnet gets its own WireGuard configuration. Devices come in two kinds, listed in separate tables on the `Devices` page:

- **Servers** — a StartOS server that may configure the gateway on its own behalf: injecting DNS records for its private domains and auto-publishing ports (via PCP/UPnP). Both capabilities are on by default for a Server.
- **Clients** — a plain peer such as a phone or laptop that uses the tunnel for connectivity only, with no gateway-configuration abilities.

> [!NOTE]
> Adding or removing a device restarts the tunnel's WireGuard interface and temporarily interrupts traffic for all devices that remain configured.

## Adding a Device

1. In StartTunnel, navigate to `Devices` and click **Add** — on the **Servers** table for a StartOS box, or on the **Clients** table for a phone or laptop. Which button you click sets the device's kind (there is no kind selector in the form).

1. Fill out the form:
   - Give the device a name (e.g. "Start9 Server", "Phone", "Laptop").
   - Select a subnet (the default is fine).
   - Accept or choose an IP address on the subnet (the default is fine).
   - Optionally set the [outbound IP](#outbound-ip) — the WAN address the device's traffic leaves from.
   - For a Server, **Allow DNS injection** and **Allow auto-publish** are enabled by default; uncheck either to withhold that capability. A Client has neither.
   - Click "Save".

1. Download the resulting `start-tunnel.conf` (or copy to your clipboard).

1. Import the config into the appropriate app on the device:
   - **StartOS server**: Navigate to `System > Gateways`, click "Add", name the gateway (e.g. "StartTunnel"), upload or paste the config, and click "Save". The config's `# inbound: yes` marker lets StartOS identify it as an inbound/outbound gateway, and each service interface automatically acquires new addresses corresponding to it.
   - **Phone or tablet**: Scan the QR code shown in StartTunnel using the [WireGuard app](https://www.wireguard.com/install/).
   - **Laptop or desktop**: Download the config and import it into the [WireGuard app](https://www.wireguard.com/install/).

> [!NOTE]
> The **WireGuard endpoint** in the config dialog defaults to the host in your browser's URL, independently of the [outbound IP](#outbound-ip). Edit it to an IPv4 address, IPv6 address, or DNS name reachable from the device, then click **Generate config**. The file, clipboard copy, and QR code use the same generated config. An HTTPS reverse proxy may not forward WireGuard UDP: choose the tunnel host's reachable address in that case. The configured WireGuard port is retained; the browser's HTTP port is not used. The endpoint affects only the generated config, not WAN assignments or forwarding. For CLI use, supply `device show-config --endpoint <HOST>`; see [Hosting behind NAT](#hosting-behind-nat).

## Sending all traffic through the tunnel

A client's config normally carries only the subnet's IPv4 traffic, plus all IPv6 traffic if the subnet has an [IPv6 prefix](/start-tunnel/ipv6.html). Everything else uses the device's own connection. To send all of a phone's or laptop's Internet traffic through your VPS instead:

1. Open the device's config and check **Send all traffic through the tunnel**.

1. Click **Generate config**, then import the new config on the device in place of the old one.

From the CLI, add `--all-traffic` to `device show-config`. Websites then see the device's [outbound IP](#outbound-ip) rather than its own address, and the traffic counts toward your VPS's [monthly transfer](/start-tunnel/installing.html#network-speed-and-monthly-transfer). If the subnet has no IPv6 prefix, the device cannot reach IPv6-only sites while connected.

On Windows, the WireGuard app also blocks everything outside the tunnel while such a config is active, including your local network. To allow it, edit the tunnel in the app and uncheck **Block untunneled traffic (kill-switch)**. The same applies to configs from a subnet with an IPv6 prefix.

The choice applies only to the config you generate. It is not saved, so the next config you open or rotate starts without it. StartOS servers do not need it: choose StartTunnel as their [outbound gateway](/start-os/outbound-vpn.html).

## Server capabilities

A Server has two independently-toggleable capabilities, shown as switches in the Servers table:

- **DNS injection** — lets the server manage the DNS records StartTunnel serves for your private domains (see [DNS Records](/start-tunnel/dns-records.html)).
- **Auto-publish** — lets the server publish its own ports via PCP/UPnP (see [Published Ports](/start-tunnel/published-ports.html)).

Only enable these for servers you trust. Clients have neither capability.

## Changing a device's role

Use a device's actions menu to **Change to Server** or **Change to Client**. Changing to Server turns both Server capabilities on; changing to Client turns them off and moves the device to the Clients table.

## Outbound IP

By default a device's outbound traffic leaves from its subnet's [outbound IP](/start-tunnel/subnets.html#outbound-ip). On a VPS with more than one public IPv4 address, you can override this per device with the **WAN IP** field in the device's Add/Edit dialog — choose **Subnet default** to inherit the subnet's setting (the address it resolves to is shown in parentheses), or a specific address to pin this device's egress. On a single-IP VPS there is only one choice, so leave it on **Subnet default**. To add another public IPv4 address to your VPS, see [IPv4](/start-tunnel/ipv4.html).

## Hosting behind NAT

If the StartTunnel host has a private local address behind an upstream NAT,
configure its WAN assignment separately from the public WireGuard endpoint.
For example, with host address `192.168.1.10`, upstream public address
`203.0.113.10`, subnet `10.59.0.1/24`, and peer `10.59.0.2`, run on the
StartTunnel host:

```bash
start-tunnel subnet 10.59.0.1/24 set-wan --wan-ip 192.168.1.10
start-tunnel device show-config 10.59.0.1/24 10.59.0.2 --endpoint 203.0.113.10
```

To assign only this peer instead of the whole subnet, use
`start-tunnel device set-wan 10.59.0.1/24 10.59.0.2 --wan-ip 192.168.1.10`.
The WAN assignment controls both outbound SNAT and the local address used for
published-port keys. Set it to the host's assigned local address, not the public
address held by the upstream router. The endpoint override is supplied each time
you generate a config and leaves that WAN assignment unchanged. You can also
use the UI config dialog, which starts with the browser URL's host and lets
you edit it before downloading or scanning the config.

On the upstream router, forward the configured WireGuard UDP port to
`192.168.1.10` on the same port. The generated config retains that WireGuard port.
For a service on peer port `443`, create a manual forward:

```bash
start-tunnel port-forward add 443 10.59.0.2:443
```

This forward's key is `192.168.1.10:443`; use that local address when managing it,
for example `start-tunnel port-forward remove 192.168.1.10:443`. Forward the
corresponding service ports on the upstream router to `192.168.1.10` as well
(StartTunnel's plain IPv4 forwards cover both TCP and UDP). Public clients connect
to `203.0.113.10`.

The operator owns the upstream NAT and firewall rules. PCP/UPnP auto-publishing
on StartTunnel does not configure the upstream router; use manual forwards for
this workflow. A shared or carrier-grade NAT requires control of upstream port
mappings or a dedicated public address.

## IPv6

If a device's subnet carries an [IPv6 prefix](/start-tunnel/ipv6.html), the device gets its own stable, globally-routable IPv6 address, shown in the **IPv6** column of the Servers and Clients tables. The address is computed from the prefix and the device's tunnel IP, so it never changes. It is the address to use when opening a pinhole from the CLI or adding a manual **AAAA** record on the [DNS Records](/start-tunnel/dns-records.html) page.

## Rotating a device's keys

To replace a device's WireGuard keys, use the device's actions menu and choose **Rotate keys**, or run `start-tunnel device rotate-keys <SUBNET> <IP>`. StartTunnel returns the new configuration after applying the change. It keeps the device's name, IP addresses, published ports, and pinholes. Automatic mappings still expire on their usual schedule if the device stops renewing them.

All peers briefly disconnect while StartTunnel reloads WireGuard. Use a management connection that does not depend on the tunnel. The selected device's old configuration stops working once the change is applied. On a StartOS server, use [Update config](/start-os/gateways.html#updating-a-gateways-config) on the existing gateway. On other devices, replace the existing configuration using the WireGuard app.

If you lose the response, use **View Config** or `start-tunnel device show-config` to retrieve the saved configuration. If StartTunnel reports that it saved the change but could not apply it, restart the StartTunnel service before relying on the replacement keys.

## Removing a Device

1. Navigate to `Devices`, select the device, and click "Remove".

The removed device's WireGuard configuration no longer works.
