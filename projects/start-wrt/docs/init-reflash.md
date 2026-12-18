# StartWRT Init & Reflash Proposal

## Context

StartWRT routers use **two separate passwords** set at different times:

| Password           | Set by                               | When                                                       | Purpose               |
| ------------------ | ------------------------------------ | ---------------------------------------------------------- | --------------------- |
| **WiFi password**  | Hardware vendor (during manufacture) | Programmed into EEPROM tag 0x2F                            | WPA2-PSK WiFi access  |
| **Admin password** | End user                             | First GUI access after unboxing, factory reset, or reflash | Web UI authentication |

The WiFi password is a unique **12-character** string from a 68-char unambiguous charset, printed on a sticker on the bottom of the device. It provides **~73 bits of entropy**, making rainbow table attacks infeasible even with a static SSID.

The admin password is user-chosen (minimum 12 characters, any format) and stored in `/etc/shadow` on the overlay filesystem.

### Password lifecycle

| Stage                          | WiFi password                                                                                                            | Admin password                                   | Other settings                           |
| ------------------------------ | ------------------------------------------------------------------------------------------------------------------------ | ------------------------------------------------ | ---------------------------------------- |
| **Manufacturing**              | Vendor programs EEPROM tag 0x2F                                                                                          | Not set                                          | Default config                           |
| **End user unboxing**          | Read from EEPROM on first boot, written to UCI                                                                           | User creates via captive portal                  | User configures                          |
| **Factory reset** (no microSD) | Re-read from EEPROM on reboot                                                                                            | Cleared — user sets via captive portal on reboot | Wiped (overlay gone), firmware unchanged |
| **Keep settings** (microSD)    | Carried over in the restored `/etc/config/wireless`; written from EEPROM instead if the old system had no admin password | User sets in wizard before reboot                | **Preserved**, firmware replaced         |
| **Fresh Start** (microSD)      | Written from EEPROM by the wizard before reboot                                                                          | User sets in wizard before reboot                | Wiped, firmware replaced                 |

If EEPROM tag 0x2F is missing or invalid (DIY install on a board the vendor never programmed, or a corrupt blob), **the AP does not come up**. The operator must connect over ethernet (or serial) and either add a Wi-Fi password with the **Admin** profile in the web UI, which also enables the radios, or use `startwrt-cli set-wifi-password` (see "Manual password provisioning" below) to provision one into UCI.

### Storage Architecture

The BPI-F3's persistent storage layers:

| Storage                                           | Contents                                                    | Purpose                                                                                                                                                                                                                            |
| ------------------------------------------------- | ----------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **eMMC — hardware boot partitions** (boot0/boot1) | `bootinfo` header + FSBL (u-boot SPL), FSBL mirror in boot1 | eMMC boot entry point — the K1 BootROM tries microSD first, then boots eMMC from boot0. Written by StartWRT's boot0 provisioning (flash wizard, sysupgrade, and a self-healing check on every boot), not by the raw user-area copy |
| **I²C EEPROM** (24c02, 256 bytes, bus 2 / 0x50)   | ONIE TLV blob (MAC, serial, **WiFi PMK at tag 0x2F**, CRC)  | Vendor-programmed identity + WiFi password — survives reflash, factory reset, and overlay wipe                                                                                                                                     |
| **eMMC — firmware partitions**                    | Kernel, SquashFS root, overlay                              | Main OS — factory reset wipes overlay only                                                                                                                                                                                         |
| **microSD** (removable)                           | Bootable reflash image                                      | Recovery / reflash (Part 3)                                                                                                                                                                                                        |

The EEPROM is read at runtime via the `at24` driver bound to the device tree (`/sys/bus/i2c/devices/2-0050/eeprom`). StartWRT only **reads** from the EEPROM — programming is a manufacturing responsibility. See `backend/ctrl/src/eeprom.rs` for the parser and resolution logic.

### Manual password provisioning (`startwrt-cli set-wifi-password`)

When EEPROM tag 0x2F is missing or invalid (DIY install, unprogrammed board), the daemon logs a warning at boot and brings up no AP. The operator runs `startwrt-cli set-wifi-password` (over ethernet or serial) to provision one:

- **Default mode** (`startwrt-cli set-wifi-password`) generates a random 12-character password from `PASSWORD_CHARS`, prints it to stdout, writes it to `/etc/config/wireless`, and reloads WiFi. The operator must record the printed password (it's the new sticker copy).
- **Manual mode** (`startwrt-cli set-wifi-password --manual`) prompts for a password with hidden input + confirmation. Same validation: exactly 12 ASCII characters from `PASSWORD_CHARS`.

**Persistence semantics:** the password set by this utility lives only in the overlay (`/etc/config/wireless`). Factory reset wipes the overlay → `restore_wifi_if_needed` re-reads EEPROM. If the EEPROM still has no tag 0x2F, the AP doesn't come up and the operator must provision a password again. EEPROM is canonical; the overlay is current state.

---

## Part 1: Manufacturing

### Vendor responsibilities

Manufacturing happens before the device leaves the vendor's facility. The vendor:

1. Generates a random 12-character password from `PASSWORD_CHARS` (the charset defined in `backend/ctrl/src/lib.rs`).
2. Programs the I²C EEPROM (bus 2, address 0x50) with an ONIE TLV blob containing tag 0x2F = the password (12 ASCII bytes).
3. Prints the same password on a sticker affixed to the device.
4. Flashes firmware to eMMC.

### StartWRT-side handling

`startwrt-ctrld` does not participate in EEPROM programming. On every eMMC boot, the daemon's normal-mode startup calls `restore_wifi_if_needed`, which:

1. Returns early if an admin password is set in `/etc/shadow`. A factory reset clears it; a router that has been set up keeps its own Wi-Fi config, including one with no Admin password or with radios disabled.
2. Reads EEPROM tag 0x2F, validating: ONIE magic, total_length, trailing CRC-32, tag presence, 12-byte length, every byte in `PASSWORD_CHARS`.
3. On success: writes the password to UCI, runs `wifi reload`, and brings up SSID `StartWRT`.
4. On any failure (including unprogrammed EEPROM): logs a warning and leaves the AP unconfigured. Recovery is via an **Admin** Wi-Fi password added in the web UI, or `startwrt-cli set-wifi-password` (above).

This means a vendor-programmed board "just works" out of the box — no on-device init step is required after firmware flashes.

### Password Character Set

| Category  | Characters              | Count  |
| --------- | ----------------------- | ------ |
| Uppercase | `A-Z` minus `I`, `O`    | 24     |
| Lowercase | `a-z` minus `l`         | 25     |
| Digits    | `2-9`                   | 8      |
| Special   | `! @ # $ % ^ & * = + ?` | 11     |
| **Total** |                         | **68** |

12 chars × 68-char set ≈ **73.0 bits entropy**

The same charset is enforced by:

- `backend/ctrl/src/eeprom.rs::read_wifi_password` (rejects non-charset bytes from EEPROM)
- `backend/ctrl/src/init.rs::validate_password` (validates manual entry in `set-wifi-password --manual`)

---

## Captive Portal Mechanism

Both first-time setup (Part 2) and reflash (Part 3) use the same mechanism:

1. **DNS hijacking** — `dnsmasq` configured with `address=/#/<router IP>` makes all DNS queries resolve to the router, and DHCP option 114 advertises `http://<router IP>/` as the captive-portal URI.
2. **Forwarding block** — the nftables table `inet startwrt_captive` rejects forwarded traffic and redirects port 53 to the router, so clients using their own DNS server, Private DNS, or DNS-over-HTTPS stay inside the portal too.
3. **Captive portal detection** — Modern OSes probe known URLs on network join. When DNS hijacking redirects these probes, the OS detects a captive portal and auto-opens a browser pointed at the router's setup page.
4. **Host gate** — While the portal is active, the web server answers a request for any name other than `router.lan` or an address literal with a redirect to `http://router.lan/`, and declines the TLS handshake for any other SNI rather than presenting the `router.lan` certificate. A website typed into a browser therefore lands on the setup page under the router's own name, and the OS probes receive the redirect that signals a portal.

Both scenarios use the same `StartWRT` SSID and the same EEPROM-derived WiFi password. They differ only in what the setup page does.

---

## Part 2: First-Time User Setup (Unboxing / Factory Reset)

After unboxing or factory reset, WiFi works immediately but no admin password is set. A captive portal on the main network forces setup before normal use.

```
1. User powers on router (or reboots after factory reset)
2. Daemon reads EEPROM → writes WiFi password to UCI → AP "StartWRT" comes up
3. User connects to WiFi "StartWRT" using sticker password
4. No admin password → captive portal active (all DNS queries → router IP)
5. OS detects captive portal → auto-opens browser with setup page
6. GUI prompts: "Create admin password"
7. User creates password (minimum 12 characters)
8. User confirms password
9. SHA-512 crypt → /etc/shadow
10. DNS hijacking disabled → normal browsing resumes
11. Page shows "Setup complete" and links to router.lan
```

The captive portal ensures the admin password cannot be ignored — all internet access is blocked until setup is complete. If the user dismisses the captive portal popup, native apps and browsing remain broken until they open a browser and reach the setup page.

Implementation: while `/etc/shadow` holds no root hash, dnsmasq resolves every name to the router (`address=/#/<router IP>`) and the nftables table `inet startwrt_captive` rejects forwarded traffic and redirects port 53 to the router. Both are removed once the password is set. Unlike the reflash captive portal, `max_num_sta` is not restricted — the device is already on a private network protected by the sticker password.

> **Note**: After a reflash, the admin password is set in the captive portal wizard (Part 3), so this flow only applies to unboxing and factory reset.

---

## Part 3: Reflash / Reset Flow

### Trigger

Boot from **microSD card** with StartWRT image. U-Boot prioritizes microSD.

### Setup-mode AP

In setup mode, `startwrt-ctrld` reads EEPROM tag 0x2F at startup and brings up the same `StartWRT` SSID used for normal operation, with `max_num_sta=1` to limit the wizard to a single client. If tag 0x2F is missing, the daemon logs a warning, no AP comes up, and the wizard remains reachable over ethernet only.

| Setting       | Value                                  |
| ------------- | -------------------------------------- |
| **SSID**      | `StartWRT`                             |
| **Password**  | EEPROM tag 0x2F (sticker password)     |
| **Security**  | WPA2-PSK                               |
| `max_num_sta` | `1` (single-client limit during setup) |
| **DNS**       | All queries resolve to router IP       |

The user connects to `StartWRT` using the sticker password. The captive portal redirects all requests to the wizard — the OS detects this and auto-opens a browser window.

### Detection Logic

| EEPROM tag 0x2F | eMMC has firmware | Wizard offers                                                                    |
| :-------------: | :---------------: | -------------------------------------------------------------------------------- |
|       Yes       |        Yes        | **Keep settings** or **Fresh Start**                                             |
|       Yes       |        No         | **Fresh Start** only                                                             |
|       No        |        Yes        | Wizard reachable over ethernet only; offers **Keep settings** or **Fresh Start** |
|       No        |        No         | Wizard reachable over ethernet only; offers **Fresh Start**                      |

In the "No EEPROM password" rows, a Fresh Start boots without WiFi; Keep settings keeps the restored Wi-Fi config. Recover by adding an **Admin** Wi-Fi password in the web UI, or with `startwrt-cli set-wifi-password`.

### Path A: Keep settings (new admin password)

Physical access (microSD) = sufficient authorization.

```
 1. Detect onboard disk with config + firmware
 2. User selects "Keep settings"
 3. Create admin password (minimum 12 characters)
 4. Confirm admin password
 5. Backup config files (sysupgrade conffiles list, excluding /etc/shadow and /etc/startwrt/auth.db)
 6. Flash new firmware (replace squashfs base, wipe overlay)
 7. Provision eMMC boot partitions (boot0/boot1: bootinfo + FSBL, skipped when already current)
 8. Restore config files
 9. Write admin hash → /etc/shadow on new overlay
10. Mark overlay FS_STATE_READY so first boot doesn't wipe it
11. "Setup complete" — "Remove the microSD card and reboot your router."
```

On first boot from eMMC: the restored `/etc/config/wireless` brings up the AP. Admin login works immediately. Config files (firewall rules, WiFi profiles, SSH keys, etc.) are preserved via `sysupgrade` conffiles. User-installed package binaries are wiped — users must reinstall packages, though their config files are retained.

`/etc/config/wireless` is preserved across Keep settings so that user-customized VLAN/profile state survives. The wizard writes the admin password, so `restore_wifi_if_needed` never overwrites the restored config.

### Path B: Fresh Start (full wipe, new admin password)

```
 1. User selects "Fresh Start"
 2. Create admin password (minimum 12 characters)
 3. Confirm admin password
 4. Wipe onboard disk config overlay entirely
 5. Flash fresh firmware
 6. Provision eMMC boot partitions (boot0/boot1: bootinfo + FSBL, skipped when already current)
 7. Write admin hash → /etc/shadow on new overlay
 8. Write the browser's timezone → /etc/config/system on new overlay
 9. Write the EEPROM WiFi password → /etc/config/wireless on new overlay
10. Mark overlay FS_STATE_READY
11. "Setup complete" — "Remove the microSD card and reboot your router."
```

On first boot from eMMC: the AP comes up with the sticker password. Admin login works immediately. All settings start fresh except the timezone, taken from the browser.

### Package Management

All packages required by StartWRT are included in the firmware image. Both Keep settings and Fresh Start wipe the overlay, so user-installed package binaries are always removed to avoid conflicts with the new firmware or UCI config files. The Keep settings path preserves config files via `sysupgrade` conffiles — so package configs survive even though binaries are wiped. Users will need to reinstall any additional packages after reflash.

### Web UI Architecture

| Component    | Details                                              |
| ------------ | ---------------------------------------------------- |
| **Frontend** | Angular app from microSD image                       |
| **Backend**  | `startwrt-ctrld` in "setup mode"                     |
| **Access**   | Captive portal (DNS hijack → any URL reaches wizard) |

Setup mode is detected by `setup::is_setup_mode`: if the boot device is _not_ an eMMC, the daemon enters setup mode. The daemon mounts the same RPC surface and HTTP routes in both modes; what the wizard relies on is that `setup.status` and `setup.get-pubkey` require no authentication and `/api/setup/flash` sits outside the RPC session middleware. The wizard encrypts the admin password to the `setup.get-pubkey` key before posting it to `/api/setup/flash`. Other RPC methods need a session, except `auth.check-initialized`, `system.info`, `system.newer-versions`, and `system.get-timezones` (no auth) and the login methods `auth.login` and `auth.set-initial-password`.

### Boot Detection

```
microSD boot (setup mode)?
├── Yes → Read EEPROM tag 0x2F
│         ├── Found → Start "StartWRT" AP (max_num_sta=1) → captive portal → wizard
│         └── Missing → Skip AP setup; wizard reachable over ethernet only
└── No  → Normal boot: admin password set in /etc/shadow?
          ├── Yes → Normal operation (Wi-Fi config left as is)
          └── No  → Captive portal active (forces admin setup before normal browsing),
                    and read EEPROM tag 0x2F:
                    ├── Found → Write to UCI, reload WiFi
                    └── Missing → Log warning, no AP. Recover via an
                                   Admin Wi-Fi password in the web UI
                                   or startwrt-cli set-wifi-password
```

---

## Design Notes

### WiFi PSK and Security Profiles

Passphrase as `iface.key` is fully compatible with identity PSK. The code in `wifi.rs` treats the key as an opaque string (read/write pass-through). Hostapd derives the PMK internally from the passphrase. Per-profile PSKs in `wpa_psk_file` are processed independently.

```
WiFi Interface (iface.key = sticker password)
├── dynamic_vlan = ALLOWED
├── WifiStation { key: "profile1_pass", vid: 101 }
└── Default: sticker password → no VLAN → main LAN
```

### Why Plaintext, Not PMK

The sticker password is physically printed on the device — storing it as plaintext in EEPROM is no less secure than the sticker itself. Hostapd derives the PMK internally from the passphrase, so there is no need for the backend to perform PBKDF2-SHA1 derivation. Storing plaintext simplifies the codebase (no `pbkdf2`/`sha1`/`hmac` dependencies) and makes the stored value directly usable as a WPA2 passphrase without conversion.

### WiFi Key in UI

Wi-Fi > Passwords lists the AP passphrase as the **Default** password (Admin profile), masked, with show and copy buttons. Users who lose the sticker can read it there or read tag 0x2F over ssh (`hexdump /sys/bus/i2c/devices/2-0050/eeprom`), and can replace it on that page (add an Admin password, delete Default) or with `startwrt-cli set-wifi-password`. Either way only UCI changes — EEPROM remains the canonical fallback after factory reset.

---

## Implementation

### Files

| File                                     | Purpose                                                                                        |
| ---------------------------------------- | ---------------------------------------------------------------------------------------------- |
| `backend/ctrl/src/eeprom.rs`             | ONIE TLV parser, CRC-32 verification, tag 0x2F reader                                          |
| `backend/ctrl/src/init.rs`               | `set_wifi_password` (default + manual modes), `configure_wifi`, `restore_wifi_if_needed`       |
| `backend/ctrl/src/setup.rs`              | Reflash mode: disk detection, conffiles backup/restore, overlayfs management                   |
| `backend/ctrl/src/flash.rs`              | Raw eMMC flash from microSD, partition manipulation                                            |
| `backend/ctrl/src/bins/cli.rs`           | CLI dispatch — exposes `set-wifi-password`, `flash`, `verify`                                  |
| `backend/ctrl/src/bins/daemon.rs`        | Boot-time WiFi auto-restore, setup-mode detection, flash HTTP handler                          |
| `backend/files/usr/sbin/startwrt-serial` | Serial dispatcher (prints setup-mode hint, drops to login — no longer calls into startwrt-cli) |
| `web/` (setup wizard)                    | Angular wizard UI                                                                              |

### Reusable Code

| Source                                     | Reuse                                             |
| ------------------------------------------ | ------------------------------------------------- |
| `auth.rs` — `rpassword::prompt_password()` | No-echo prompting in `set-wifi-password --manual` |
| `start-core::util::io::AtomicFile`         | Atomic write pattern for `/etc/shadow`, conffiles |
| `uciedit` crate                            | UCI config writing                                |
| `wifi.rs`                                  | WiFi PSK + dynamic VLAN structure                 |
| `projects/start-os/web/setup-wizard/`      | Angular wizard reference                          |

### New Dependencies

None — plaintext password storage in EEPROM eliminates the need for `pbkdf2`, `hmac`, `sha1`. ONIE TLV parsing and CRC-32 are implemented in-tree (`eeprom.rs`).

---

## Verification

| #   | Test                          | Verify                                                                                                                      |
| --- | ----------------------------- | --------------------------------------------------------------------------------------------------------------------------- |
| 1   | Charset validation            | 12-char valid passes; ambiguous/wrong-length rejected (`init::validate_password`, `eeprom::read_wifi_password`)             |
| 2   | TLV parsing                   | Vendor blob parses; bad magic, bad CRC, truncated headers rejected (`eeprom::tlv::tests`)                                   |
| 3   | EEPROM read on hardware       | `read_wifi_password()` returns the sticker password on a vendor-programmed board                                            |
| 4   | Unprogrammed EEPROM           | All-0xFF blob → `Ok(None)`; daemon logs warning, no AP comes up                                                             |
| 5   | WiFi connectivity             | Passphrase from EEPROM works with hostapd WPA2-PSK                                                                          |
| 6   | First-time admin              | GUI prompts for admin password when unset                                                                                   |
| 7   | Factory reset                 | Overlay wiped → daemon re-reads EEPROM → WiFi restored, admin unset, captive portal active                                  |
| 8   | Update path                   | Settings preserved (including `/etc/config/wireless`), `/etc/shadow` rewritten, admin re-prompted only if not set in wizard |
| 9   | Fresh Start                   | Everything wiped, WiFi written from EEPROM before reboot, admin re-prompted only if not set in wizard                       |
| 10  | Identity PSK                  | After reset, sticker WiFi works; profiles can be recreated                                                                  |
| 11  | `set-wifi-password` (default) | Generates 12-char password, prints to stdout, AP comes up with that key                                                     |
| 12  | `set-wifi-password --manual`  | Hidden prompt + confirmation; rejects bad length / non-charset entries                                                      |
| 13  | Recovery from missing EEPROM  | `set-wifi-password` brings AP up; factory reset clears overlay → AP gone again until utility re-run                         |
