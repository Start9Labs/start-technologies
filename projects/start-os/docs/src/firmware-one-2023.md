# Flashing Firmware - Server One (2023)

The Server One (2023) is an Intel NUC11ATKC2 with the ATJSLCPX BIOS. Intel has discontinued the NUC line, and ASUS now publishes its BIOS updates. Start9 has tested ASUS's release 0049 on this server.

This page updates the BIOS of the Server One (2023) only. **If you were told to "_flash your device_", you are looking for [Installing StartOS](installing-startos.md) instead.**

## Required Equipment

- A monitor and keyboard.
- A USB stick, formatted FAT32.

## BIOS Update Steps

> [!WARNING]
> Check the installed BIOS version before flashing: in StartOS, [connect via SSH](ssh.md) and run `sudo dmidecode -s bios-version`, which prints a version like `ATJSLCPX.0043.2023.1004.1549`. If it is already the version you are about to flash, or newer, skip the flash. Never flash an older version.

1. From the [ASUS NUC11ATKC2 support page](https://www.asus.com/supportonly/nuc11atkc2/helpdesk_bios/), download the latest **BIOS Update Version … for NUC11ATx series**.

1. Extract the downloaded `.zip`. Inside it, in the `Capsule File for BIOS Flash through F7` folder, is the `.CAP` file, such as `ATJSLCPX.0049.CAP`. Copy that file alone to the root of the USB stick. The firmware cannot read the `.zip` itself.

1. Insert the power cable, video cable, keyboard and the USB stick into the Server One.

1. Power the unit on and continually press `F7` (`Fn`+`F7` on some keyboards) to open the BIOS Flash Update screen.

1. Select the USB stick, then the `.CAP` file, pressing `Enter` each time. Press `Enter` again when prompted to confirm the update.

1. Wait for the server to restart before removing the USB stick. Do not power off the server during the update.

See the **F7 Update** section of the [ASUS BIOS update README](https://dlcdnets.asus.com/pub/ASUS/NUC/Others/NUC-AptioV-UEFI-Firmware-BIOS-Update-Readme_01232024.pdf) for the full procedure.

## Start9's BIOS Settings

Start9's update from 0043 to 0049 preserved these settings. If the settings reset during an update or after loading BIOS defaults, restore them here.

1. Power the unit on and continually press `F2` to enter the BIOS settings.

1. Arrow up, then right to the `Power` menu (near the top right).

1. Arrow to `Secondary Power Settings` at the bottom.

1. Arrow down to `After Power Failure` and set the value to "Power On".

1. Arrow to `Wake on LAN from S4/S5` and set the value to "Stay Off".

1. Arrow up, then over to the `Boot` menu (top right).

1. Arrow down to `Boot Priority`.

1. Set _all 4_ `UEFI PXE & HTTP Network` boot options to "Disabled".

1. Arrow down to `Boot USB Devices First` and enable (check) it.

1. Hit `F10` to save changes and exit, followed by "Yes".
