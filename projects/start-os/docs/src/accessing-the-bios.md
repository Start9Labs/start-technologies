# Accessing the BIOS

How to open the firmware setup screen and the one-time boot menu on each Start9 server, and which settings Start9 changes from the manufacturer's defaults. You should almost never need either: a Start9 server boots a USB installer on its own and comes configured from the factory.

## When you need it

- **A USB installer still will not boot on a Server One.** After flashing the drive again as described in [My server boots into StartOS instead of the USB installer](faq.md#my-server-boots-into-startos-instead-of-the-usb-installer), select it from the one-time boot menu.
- **Updating the firmware** of a Server Pure or a Server One (2023), as described in [Server Pure Firmware](firmware-pure.md) and [Server One (2023) Firmware](firmware-one-2023.md).
- **After loading the BIOS defaults**, to set back the settings Start9 changes, listed for your model below. Until then, the server may stay off after a power outage.
- **Support asks for your BIOS version** and StartOS is not running. BIOS setup shows it.

## Find your BIOS version

In StartOS, open the **Start Menu** in the upper right and select **About this server**. The **BIOS** row shows the version and has a copy button. On older StartOS releases, [connect via SSH](ssh.md) and run `sudo dmidecode -s bios-version`. If StartOS does not report a version, check BIOS setup.

## Before you start

Connect a monitor and a wired USB keyboard. A Bluetooth keyboard does not work before the operating system loads. Power the server off, then press the key for your model repeatedly from the moment you power it on. If StartOS starts instead, power off and try again, pressing sooner.

## Server One

The Server One (6600H), Server One (2026) and Server One (2024) all use AMI firmware with the same keys:

| Key   | Opens                                                                  |
| ----- | ---------------------------------------------------------------------- |
| `Del` | BIOS setup                                                             |
| `F7`  | One-time boot menu: pick a drive to boot once, such as a USB installer |
| `F4`  | Save and exit, from inside setup                                       |

On some keyboards the function keys need `Fn` held down, so save and exit is `Fn`+`F4`.

Start9 changes this setting from the manufacturer's default: **Advanced > AC Loss Control > Always On**, so the server turns itself back on after a power outage. If you load the BIOS defaults, set it back to **Always On** before you save.

## Server One (2023)

The Server One (2023) is an Intel NUC.

| Key   | Opens                            |
| ----- | -------------------------------- |
| `F2`  | BIOS setup                       |
| `F10` | One-time boot menu               |
| `F10` | Save and exit, from inside setup |

If StartOS starts before the boot menu appears, use the power button instead: with the server off, hold the power button for three seconds and release it. A menu of keys appears; press `F10` there.

The settings Start9 changes from Intel's defaults, such as powering back on after a power failure and booting USB devices first, are listed in the last steps of [Server One (2023) Firmware](firmware-one-2023.md#bios-update-steps).

## Server Pure

The Server Pure runs PureBoot. Press `Esc` while it powers on to open the PureBoot Basic Boot Menu. Its settings and tools, including the firmware updates described in [Server Pure Firmware](firmware-pure.md), are under **Options**. You do not need it to install StartOS: PureBoot boots a USB drive whenever one is plugged in.
