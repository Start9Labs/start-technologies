# Outbound Traffic

Outbound traffic is every connection that leaves your network for the Internet. A **gateway** carries it: your **WAN**, or an [outbound VPN](outbound-vpn.md). You choose one gateway for the router itself, and each [Security Profile](security-profiles.md) follows it unless you give the profile its own.

## Where to Find It

- **Router** — `Internet > Outbound Traffic`. Applies to connections the router makes itself, and to every profile set to **Use system gateway**.
- **Profile** — the **WAN / Internet** and **DNS** tabs when you add or edit a profile. Applies to that profile alone.

## Gateway

On the Outbound Traffic page, **Gateway** is **WAN**, your regular Internet connection, or one of your enabled outbound VPNs.

On a profile, **Gateway** is **Use system gateway**, **WAN**, or a VPN. **Use system gateway** follows the Outbound Traffic page and is the default. A profile's own choice always takes precedence: a profile set to **WAN** stays on your regular connection when you move the router to a VPN.

Changing a gateway interrupts connections that use it.

## DNS

**DNS** is **Use gateway DNS** or **Static**.

- **Use gateway DNS** — the WAN's servers are set in [WAN Settings](wan.md#dns), and a VPN's on its [detail page](outbound-vpn.md#dns).
- **Static** — up to three servers of your own, reached through the selected gateway. Each has an optional **Secure (DoH)** toggle.

Static servers on the Outbound Traffic page are for the router's own lookups. A profile that uses the system gateway still resolves through that gateway's DNS, unless the profile has static servers itself.

## What the Router's Gateway Carries

Update checks, update downloads, dynamic DNS updates, and anything else the router starts use the selected gateway, for both the DNS lookup and the connection. A few connections always use the WAN:

- **The VPN's own encrypted connection** to its server, and the lookup of that server's address. A VPN that connects via another VPN uses that VPN instead.
- **Time sync**, and the lookup of the time servers. A VPN needs a correct clock to connect, so a router that starts with the wrong time could not fix it through the VPN.
- **Replies** to connections that arrive on the WAN, such as [Remote Access](settings.md#remote-access), [published ports](published-ports.md), and [inbound VPNs](inbound-vpn.md).

## Leak Prevention

A selected VPN is a kill switch. If it goes down, the traffic assigned to it stops instead of moving to your WAN. With the router on a VPN, update checks and downloads fail until the VPN is back or you select another gateway. The same applies to IPv6 when the VPN does not carry it.

> [!NOTE]
> On a router where you installed StartWRT over OpenWrt, DNS forwarders you had added to dnsmasq are kept. If one points outside your local networks, the router refuses to use a VPN as its gateway until you remove it, because those lookups would bypass the VPN.

You cannot disable or delete a VPN while the router or a profile uses it. Select another gateway for them first.

## Recommended Settings

- **Most networks:** leave the router on **WAN** and every profile on **Use system gateway**.
- **Privacy for particular devices:** leave the router on **WAN** and select a VPN on the profiles that need it.
- **Privacy for everything:** select the VPN on the Outbound Traffic page. Set any profile that must keep your regular connection to **WAN**.
