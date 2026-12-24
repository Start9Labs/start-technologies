# FAQ

Common issues encountered during setup and daily use of StartOS, including a USB installer that will not boot, a moved drive that will not boot, network connectivity problems, diagnostic mode, clock sync failures, domains that do not resolve, running out of storage, running two copies of a service, and service-specific troubleshooting.

## Do I need a surge protector for my server?

Yes. **Always plug your server into a surge protector — never directly into the wall.** Servers are always-on devices, and a single power surge (from lightning, utility events, or appliances cycling on the same circuit) can permanently damage your hardware and corrupt your data drive. A standard surge protector is the minimum requirement. An [uninterruptible power supply (UPS)](surge-and-ups.md) is strongly recommended, as it also protects against brownouts and gives you time to shut down cleanly during a power loss.

## I do not have access to Ethernet

Ethernet is strongly recommended. Servers are always-on, critical devices and should use a wired connection. However, if you do not have access to a router, such as in a work or school environment, there are two options:

- **Server has a WiFi card** (DIY builds only — Start9 servers do not ship with one): Connect a monitor and keyboard to your server (kiosk mode). If no Ethernet interface is detected, you will be prompted to connect to a WiFi network. See [WiFi](wifi.md) for more details.

- **Server does not have a WiFi card**: Use a WiFi extender to bridge the local WiFi network to Ethernet, then connect your server to the extender. The extender below has been tested with StartOS, but others should also work.
  - [TP-Link AC750 WiFi Range Extender](https://www.amazon.com/TP-Link-AC750-WiFi-Range-Extender/dp/B07N1WW638)

## StartOS boots into "Diagnostic Mode"

If you encounter Diagnostic Mode, your best bet is to stop clicking and [get help](https://start9.com/help).

In Diagnostic Mode your server always answers over `http://`, at its usual name or IP address: type `http://server-name.local/` in full, `http://` included. Its `https://` address may not connect, and a page you already had open does not switch to Diagnostic Mode by itself.

## My server boots into StartOS instead of the USB installer

A Start9 server boots from a USB installer on its own, with nothing to press and no setting to change. If yours starts StartOS as usual with the installer plugged in, the USB drive is almost always the problem:

1. Confirm the drive was **flashed** with the StartOS `.iso` in balenaEtcher, as described in [Flash](installing-startos.md#flash). Formatting a drive and copying the file onto it produces a drive that will not boot. The [Server Pure](firmware-pure.md) and [Server One (2023)](firmware-one-2023.md) firmware pages describe a different procedure for a different purpose; do not use them to install or update StartOS.

1. Flash the drive again, and use a different USB drive if you have one. Plug it into a USB 3 port, typically blue or marked "SS".

On a Server One, if a freshly flashed drive still does not boot, connect a monitor and keyboard, open the one-time boot menu as described for your model in [Accessing the BIOS](accessing-the-bios.md), and select the USB drive. On a Server Pure, USB boot is automatic; if a freshly flashed drive does not boot it, [get help](https://start9.com/help).

For other hardware, see the [install guide](installing-startos.md#install) and the [Community Hub](https://community.start9.com). When firmware starts the installed disk first, StartOS searches for a plugged-in installer and boots it automatically. This works through both the normal and fallback UEFI loaders, so a correctly flashed plugged-in installer always takes priority over installed StartOS.

## My server will not boot after I moved its drive to another server

If the new server's firmware sees the drive but StartOS does not start, reinstall StartOS on it with your data kept. Flash a USB drive with the **latest** StartOS release, boot the server from it as described in [Installing StartOS](installing-startos.md), and choose **Preserve** when the installer finds your existing StartOS data. Your services and data are kept.

## During initial setup, I am unable to connect to "start.local".

1. Confirm that the server is plugged into power and Ethernet

1. Confirm that your phone/computer is connected to the same network as the server.

1. Confirm your phone/computer is _not_ connected to a "Guest" network

1. Confirm you are _not_ using the Tor Browser.

1. Confirm your phone/computer is _not_ using a VPN, or that if you are, that it allows LAN connections, such as the examples below:
   - Mullvad - Go to `Settings -> VPN Settings -> Local Network Sharing`
   - ProtonVPN - Go to `Preferences -> Connection -> Allow LAN Connections`

1. Very rarely, your firewall settings may block mDNS. In this case:
   - From your browser, navigate to your router configuration settings. This is usually an IP address such as 192.168.1.1. A simple web search will usually reveal how to access the router configuration settings for a particular brand.
   - Once in the router config settings, find the section that lists the devices on your network. You should see a device labeled `start`. Take note of the associated IP address and enter it into your browser's URL field to enter the setup.

1. Log into your router (the directions for which can be found with a simple web search for your router model and 'how to log in'). Once you are in your router, find the device labeled "start", and visit its associated IP address, which will look something like: `192.168.1.9`

## I am unable to connect to my server's "server-name.local" URL

1. First, try [these steps](#during-initial-setup-i-am-unable-to-connect-to-startlocal). If none resolve the issue, continue below.

1. If your phone/computer is on a VPN (including WireGuard/StartTunnel), `.local` can fail to resolve while it's connected — Android in particular [excludes VPN connections from mDNS resolution](https://source.android.com/docs/core/ota/modular-system/dns-resolver). Over StartTunnel this is handled for you: a connected StartOS server automatically injects a DNS record for its `.local` name (as long as DNS injection is enabled for that server — the default), so it resolves through the tunnel. If injection is turned off, disconnect the VPN or add a manual record — see [this StartTunnel FAQ entry](/start-tunnel/faq.html#why-cant-my-android-phone-resolve-local-addresses-while-the-tunnel-is-on).

1. Hard refresh the browser:
   - Linux/Windows: `ctrl+shift+R`
   - macOS Firefox: `cmd+shift+R`
   - macOS Safari: `cmd+option+E`, then `cmd+R`

1. Make sure you have successfully followed the [Local Access](lan.md) instructions for your device.

1. If using Firefox from Mac, Windows or Android, ensure you have set `security.enterprise_roots.enable` to `true` in `about:config` per the [instructions](trust-ca.md#3-mozilla-apps-firefox-thunderbird-librewolf)

1. Try connecting using your server's IP address. If this works, it means your issue is specific to `.local`. Try clearing your browser cache and/or restarting your phone/laptop/router. If all fails, try restarting your server.

1. Try connecting using a different browser on the same device. If this works, it means you need to clear cache on your current browser.

1. Try connecting using a different device. If this works, it means you need to clear cache on your current browser and/or restart your current device.

1. Try visiting `http://server-name.local/`, typed in full with `http://` in front. A server in [Diagnostic Mode](#startos-boots-into-diagnostic-mode) always answers there, even when its `https://` address does not.

1. Try restarting your router.

1. Try restarting your server. Be patient and give it plenty of time to come back online.

## I am unable to reach a service at its domain name

Whether the domain is [public](clearnet.md) or [private](private-domains.md), start by asking DNS directly, before clearing caches or toggling settings. The answer, and which server gave it, tells you which case below you are in. On the device that cannot connect, open a terminal and run:

```
nslookup service.example.com
```

The `Server:` line is the resolver your device actually used, and the address underneath is its answer. Then ask a public resolver the same question:

```
nslookup service.example.com 1.1.1.1
```

If you would rather not use a terminal, paste the domain into [dnschecker.org](https://dnschecker.org) for the public half; it asks many public resolvers at once.

- **The public resolver returns your gateway's address, but your own resolver returns nothing, `0.0.0.0`, or a different address.** The resolver your device is using is filtering the name; the browser typically shows a `DNS_PROBE_…` error while other sites load fine. The usual culprits are the ad, tracker or malware blocking built into privacy VPN apps (ProtonVPN's NetShield, Mullvad's DNS content blocking, NordVPN's Threat Protection), a Pi-hole or AdGuard Home on your network, a filtering DNS service such as NextDNS, or a browser's "secure DNS" setting. Turn the feature off or allow your domain in it. Your server is not involved.

- **Neither resolver returns anything, and the domain is public.** The DNS record is missing or has not propagated yet, which can take a few hours. Check the record at your registrar against [Set Up DNS Records](clearnet.md#set-up-dns-records), and re-run the test from the address's **Settings** on the service's [Interfaces](interfaces.md) tab.

- **The domain is private.** A private domain has no public record, so a public resolver never answers for it. It resolves only through the DNS server of the gateway it was added to: on an Ethernet or WiFi gateway your router must hand out StartOS as its DNS server, and on a StartTunnel gateway your device must be connected to the tunnel _and_ using the tunnel's resolver, with [DNS injection](/start-tunnel/dns-records.html) enabled for the server (the default). A phone runs only one VPN at a time, so turning on a privacy VPN such as ProtonVPN or Mullvad disconnects your StartTunnel tunnel and takes its resolver with it; private domains stop resolving until you switch back. If your device is connected and still gets no answer, check that the record appears on StartTunnel's DNS Records page, then re-import a freshly generated config for the device: configs generated before StartTunnel 1.1.0 have no `DNS =` line, so the device keeps asking its usual resolver. If the private domain is also a real domain with public records, a device that is not using the gateway's resolver gets the public answer instead, which can look like the name works while it points somewhere else entirely.

- **The answer is the right address, but the page still does not load.** The right address is your gateway's public IP for a public domain, and your server's LAN IP or tunnel address for a private one. DNS is not the problem. For a private domain, confirm the device is actually on that network (the tunnel is connected, or you are on the LAN) and that you have [trusted your Root CA](trust-ca.md). For a public domain, run the port-forwarding test from the address's **Settings** on the service's [Interfaces](interfaces.md) tab. If the domain uses Let's Encrypt and has no certificate yet, see [Troubleshooting Let's Encrypt](clearnet.md#troubleshooting-lets-encrypt).

## A public domain still loads after disabling it

If you previously had a service interface (or the StartOS UI) publicly accessible on a StartTunnel gateway and then disabled it, your browser may still load the page from cache. Attempting to interact will time out because the port forwarding is still active but the interface is no longer being served.

To resolve this, fully quit and restart your browser. A hard refresh or private window is usually not enough — browsers cache TCP connections more aggressively than page content, and sometimes only a full process restart will clear them.

## Clock Sync Failure

This warning means your server has not completed a successful time sync over the Internet (NTP) since it booted. The clock itself is usually still correct — it is set from the onboard hardware clock at boot — so services generally continue to run normally. Ongoing sync still matters (certificate validation, logs, and some services are time-sensitive), so the warning should not be ignored indefinitely.

The usual cause is the network path, not the server: a router or firewall blocking outbound NTP (UDP port 123), an ISP filtering it, or the `debian.pool.ntp.org` servers assigned to your region being unreliable.

To diagnose, [connect via SSH](ssh.md) and run:

```
timedatectl timesync-status
sudo journalctl -u systemd-timesyncd -b
```

The journal names each time server StartOS is trying and how the attempts fail (for example `Timed out waiting for reply`).

If the default servers are unreachable from your network, point StartOS at servers that do work from it (for example Google's and Cloudflare's):

```
sudo mkdir -p /etc/systemd/timesyncd.conf.d
printf '[Time]\nNTP=time.google.com time.cloudflare.com\n' | sudo tee /etc/systemd/timesyncd.conf.d/10-custom.conf
sudo systemctl restart systemd-timesyncd
```

Within a minute or so, `timedatectl timesync-status` should report a successful sync. If the warning in the UI does not clear shortly after that, restart your server once. The override file survives reboots; after a StartOS update, check that it is still present and re-create it if needed.

If time sync still fails, [get help](https://start9.com/help).

## "Gateway Timeout" in the StartOS UI

If the StartOS interface is already open in your browser and a message saying "Gateway Timeout" appears — when you click something, or when you try to log in — it means your browser can no longer reach your server. The wording is misleading: nothing has timed out and no gateway is involved. The page you are looking at is a copy your browser saved earlier, which is why it still loads, and why the login screen can appear even when the server is off. The moment the page needs the server, the request fails.

The usual causes:

- **The server is off, restarting, or still starting up** — including a restart it did on its own after an update.
- **The server lost its network connection** — an unplugged Ethernet cable, or a router or switch that rebooted.
- **Your device is on a different network than the server** — you switched Wi-Fi networks, or a VPN on your device is sending traffic away from your local network.
- **The server's address changed** — your router gave it a new IP address, but your bookmark or open tab still points at the old one.

To recover:

1. Check that the server is powered on and has finished booting, and that its network cable and router are connected.
2. Make sure your device is on the same network as the server. If you use a VPN, disconnect it to test.
3. Reload the page. If a plain reload still shows the saved copy, do a hard refresh — the key combinations for each browser are listed [above](#i-am-unable-to-connect-to-my-servers-server-namelocal-url). If you were using an IP address, use `https://server-name.local` instead: it follows the server even when its IP changes.

## Login says there have been too many attempts

StartOS limits password attempts, and someone guessing your password can use them all up. Select **Sign in from the command line** under the error. [SSH](ssh.md) into your server, run the command it shows, then select **Continue**. The command enrolls this browser without a password, so the UI works normally even while the guessing continues.

## Can I add a second drive to give a service more storage?

Partly. StartOS keeps every service's own data on a single data drive, the one chosen at the Select Drives step when [installing StartOS](installing-startos.md), and that data cannot move to another drive. A service that supports [shared volumes](shared-volumes.md) can keep shared files, such as a media library, on an external drive or a network share. A drive plugged in after setup can also be a [backup target](backups.md#backup-targets).

If a service is running low on space, you have these options:

- **Use a shared volume.** If the service supports shared volumes, add an external drive or a CIFS share as a [shared volume](shared-volumes.md) and give the service access to it. Large files the service keeps there no longer use the data drive.

- **Move to a larger data drive.** Install StartOS with the new drive as the data drive, then choose **Transfer** at [initial setup](initial-setup.md) and select your old data drive to move everything across. Keep the old drive connected until the transfer completes, and never boot from it as a StartOS server again.

- **Keep large files on storage the service can reach over the network.** Some services can use storage outside your server on their own. Nextcloud, for example, can attach an SMB share, a WebDAV server or an S3 bucket through its built-in External Storage app, so a large library can live on a NAS or another computer. Check the service's own instructions for what it supports. Linking one service's files into another, such as NextExplorer into Nextcloud or Immich, does not add space, since those files are on the same data drive.

## What does “Data drive metadata space is low” mean?

Btrfs needs unallocated space for metadata even when the disk metrics show free space inside existing data chunks. The upgrade migration to StartOS 0.4.0.5 starts a filtered balance on both data filesystems in the background after they are mounted; weekly maintenance reclaims unused chunks thereafter. StartOS raises this notification when unallocated space falls below 5% of a filesystem's size, capped at 10 GiB. The notification names the affected filesystem. If the warning persists, free space or [move to a larger data drive](#can-i-add-a-second-drive-to-give-a-service-more-storage).

## Can I run two copies of the same service?

Yes, but it is not officially supported. StartOS identifies a service by its package ID and installs each ID once, so a second copy means maintaining your own fork of the package under a unique ID, including its updates. It also won't work with dependent services: a service that depends on the original looks for it by ID and cannot be pointed at the fork.

1. Set up the [packaging environment](/packaging/environment-setup.html).

1. Clone the package repository, linked from the service's Marketplace listing under **Source Code**.

1. In `startos/manifest/index.ts`, change `id` (lowercase letters, digits and hyphens) and `title`.

1. Build with `make x86` or `make arm` (see the [build guide](/packaging/makefile.html)), then [sideload](sideloading.md) the `.s9pk` or publish it to a [registry of your own](/packaging/host-registry.html). Repeat for each new release, keeping your ID.

The fork is a separate service with its own settings, addresses, data and [backups](backups.md), and starts empty.

## A service is stuck stopping

Allow the service time to finish writing its data. If shutdown stays stuck during **Stop**, a service restart, a backup, a service update or a server restart, a **Force stop** button appears on the service page after 30 seconds by default. Confirm the warning to force the service to stop. StartOS retains its data and continues the operation that was waiting for shutdown. If the runtime still cannot finish stopping, StartOS rebuilds its container.

During a service update, the outgoing version also runs cleanup to prepare its data for the new version. If that cleanup stays stuck, a further Force stop confirmation lets you skip it and continue the update. Skipping cleanup can leave data incompatible with the new version. This requires a separate confirmation; the earlier shutdown confirmation does not authorize it.

> [!WARNING]
> Force stopping can lose data or leave the service in a bad state. Prefer a normal shutdown whenever possible.

To change when the button appears, set `force-stop-delay-seconds` in `/media/startos/config/config.yaml` and restart the server. The value is a nonnegative number of seconds; `0` makes force stop available as soon as shutdown begins.

From the command line, read `/public/packageData/<ID>/statusInfo` with `start-cli db dump`. Use `start-cli package force-stop <ID> <FORCE_STOP_AT>` with its current `forceStopAt` timestamp. If `forceStopSkipUninit` is true, the service is waiting on outgoing update cleanup: read that phase's deadline and add `--skip-uninit` to confirm skipping it. The server rejects early, stale or wrong-phase confirmations. The CLI does not prompt for confirmation.

## Can I give someone access to my server but not to some of its services?

No. StartOS has one administrator, protected by the master password, and no other accounts, roles or per-service permissions. Anyone who signs in to the web interface or `start-cli`, or connects over [SSH](ssh.md) with the master password or a key added under **System > SSH**, has full control of the server and every service on it: they can start, stop, configure, update and uninstall any service, run its actions, read its logs and restore it from a backup. Over SSH they also have `sudo`, which reaches every service's data and code. Because they can change how a service runs, they could also alter it to capture what you enter into it. Give administrative access only to someone you would trust with every service on the server.

To let someone use a service without administering the server, give them the service's [address](interfaces.md) and an account in that service, never the master password.

To revoke known administrative credentials, [change the master password](change-password.md) and remove their SSH keys under **System > SSH**. List web-interface and `start-cli` sessions with `start-cli auth key list` and remove unwanted ones with `start-cli auth key remove <ID>`. List bearer tokens with `start-cli auth token list` and revoke unwanted ones with `start-cli auth token remove <ID>`.

An SSH connection that is already open stays open until it ends; restarting the server closes it. Revoking credentials leaves in place any change they made to the server and any data they copied. If you no longer trust someone who had administrative access, [get help](https://start9.com/help) restoring trust in the server; changing credentials alone cannot establish that.

## My server restarted on its own

On servers with a supported hardware watchdog, StartOS keeps a watchdog timer armed with a requested timeout of one minute. If a system hang prevents the operating system from refreshing that timer, the hardware resets the server. The effective timeout depends on the device. This is an abrupt reset: in-flight writes can be lost.

An unexpected restart can also follow a power interruption or a kernel crash. To inspect the previous boot, [connect via SSH](ssh.md) and run:

```sh
sudo journalctl -b -1 -n 200 --no-pager
```

Where the kernel and firmware provide persistent crash records, StartOS preserves the systemd-pstore archive under `/media/startos/data/main/pstore/`. A watchdog reset may leave no crash record. `sudo gather-debug-info` collects available records, kernel logs, the previous boot's journal, watchdog status and NVMe power-state information for [support](https://start9.com/help).

## Issue with a particular service

If a service is misbehaving or crashing, check the [logs](logs.md) for that service — open the service and select its **Logs** tab. Look for any errors that might explain the problem. Often, the solution is to restart the service by clicking "Restart". If the issue persists, [get help](https://start9.com/help).
