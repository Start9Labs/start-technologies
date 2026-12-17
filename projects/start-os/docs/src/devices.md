# Devices

Some services need to use hardware attached to your server. A service gets a device only after you give it access. StartOS currently supports one kind of device: optical drives (CD, DVD and Blu-ray), connected by USB or built into the server. Disc-ripping services are the typical use.

## See your drives

Open **System → Devices**. Each drive shows what kind of drive it is, how it is connected, its model, whether it is **Ready** or **Unplugged**, and which services use it. A drive appears shortly after you plug it in.

## Give a service access

Select **Choose services** on a drive, switch on the services that may use it, then **Save**. Only services that support devices are listed. You can also do this from the service's **Devices** page, which appears only for services that support devices.

Plugging in a drive gives no service access to it. A service with access can send the drive any command it understands, including firmware updates, so only give access to services you trust with the drive.

## Unplug, reconnect and remove access

You can unplug and reconnect a drive while a service is running; you do not need to restart anything. StartOS remembers which services had access and reconnects them when the same drive returns.

A drive without a unique serial number is recognized by the port it is plugged into, and StartOS says so on the drive. Plug it back into the same port: in another port it appears as a new drive that no service can use. Another drive without a unique serial number gets the same access if you plug it into that port, so remove access before you swap drives.

To remove access, switch the service off and **Save**. StartOS removes the drive from the service. Some services restart when their access changes. A program that already has the drive open may keep using it until it closes it or the service restarts.

An unplugged drive stays in the list while any service has access to it. Select **Forget** to remove it, along with that access.

## Command line

See [`start-cli devices`](cli-reference.md#devices).
