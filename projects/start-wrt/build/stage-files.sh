#!/bin/bash
set -eo pipefail

cd "$(git rev-parse --show-toplevel)"
PROJECT_DIR=projects/start-wrt
source ./build/rust-build-profile.sh

ARCH=${ARCH:-riscv64}
RUST_ARCH=${RUST_ARCH:-riscv64gc}
set_build_profile
# The Rust crates are members of the monorepo workspace, so the binary lands in
# the workspace-root target/ (not the old backend/target/).
RUST_TARGET_DIR="target/${RUST_ARCH}-unknown-linux-musl/${PROFILE}"
FILES_DIR="$PROJECT_DIR/openwrt/files"

echo "==> Staging files into ${FILES_DIR}..."

# Clean previous staging
rm -rf "${FILES_DIR}"

# Single binary + symlinks for backward compatibility
mkdir -p "${FILES_DIR}/usr/bin"
cp "${RUST_TARGET_DIR}/startwrt" "${FILES_DIR}/usr/bin/startwrt"
ln -s startwrt "${FILES_DIR}/usr/bin/startwrt-ctrld"
ln -s startwrt "${FILES_DIR}/usr/bin/startwrt-cli"

# UCI config defaults from firstboot_config/
mkdir -p "${FILES_DIR}/etc/config"
for f in "$PROJECT_DIR"/backend/firstboot_config/*; do
    cp "$f" "${FILES_DIR}/etc/config/$(basename "$f")"
done

# Procd init script for startwrt-ctrld
mkdir -p "${FILES_DIR}/etc/init.d"
cat > "${FILES_DIR}/etc/init.d/startwrt" << 'INITEOF'
#!/bin/sh /etc/rc.common

START=99
STOP=10

USE_PROCD=1

start_service() {
    procd_open_instance
    procd_set_param command /usr/bin/startwrt-ctrld
    procd_set_param respawn
    procd_set_param stdout 1
    procd_set_param stderr 1
    procd_close_instance
}
INITEOF
chmod +x "${FILES_DIR}/etc/init.d/startwrt"

# Pre-creates the DNS-injection addn-hosts files before dnsmasq (START=19)
# bind-mounts them into its ujail; a file missing at that point is never
# mounted. startwrt-ctrld (START=99) rewrites them in place.
cat > "${FILES_DIR}/etc/init.d/startwrt-dnsinject" << 'DNSINJEOF'
#!/bin/sh /etc/rc.common

START=18

start() {
    uci -q show dhcp | sed -n "s/.*'\(\/tmp\/startwrt-dns-inject\.[^']*\)'.*/\1/p" \
        | while read -r f; do
        [ -e "$f" ] || : > "$f"
    done
}
DNSINJEOF
chmod +x "${FILES_DIR}/etc/init.d/startwrt-dnsinject"

cat > "${FILES_DIR}/etc/init.d/startwrt-fdl-reset" << 'FDLEOF'
#!/bin/sh /etc/rc.common

START=11

USE_PROCD=1

start_service() {
    procd_open_instance
    procd_set_param command /usr/bin/startwrt startwrt-fdl-reset
    procd_set_param stdout 1
    procd_set_param stderr 1
    procd_set_param respawn
    procd_close_instance
}
FDLEOF
chmod +x "${FILES_DIR}/etc/init.d/startwrt-fdl-reset"

# Custom SmartDNS init script — uses our generated config instead of the
# stock UCI-generated one. The stock init script generates its own config
# from UCI at /var/etc/smartdns/smartdns.conf, ignoring ours.
cat > "${FILES_DIR}/etc/init.d/smartdns" << 'SMARTDNSEOF'
#!/bin/sh /etc/rc.common
# StartWRT SmartDNS service — uses our generated config instead of UCI.
START=19
STOP=82
USE_PROCD=1

CONF="/etc/smartdns/smartdns.conf"

start_service() {
    [ -f "$CONF" ] || return
    procd_open_instance
    procd_set_param command /usr/sbin/smartdns -f -c "$CONF"
    procd_set_param respawn
    procd_close_instance
}
SMARTDNSEOF
chmod +x "${FILES_DIR}/etc/init.d/smartdns"

# Serial console dispatcher — prints a hint when booted in setup mode,
# then drops to login. WiFi provisioning is handled by startwrt-ctrld
# reading EEPROM tag 0x2F at boot; nothing here calls into startwrt-cli.
mkdir -p "${FILES_DIR}/usr/sbin"
cat > "${FILES_DIR}/usr/sbin/startwrt-serial" << 'SERIALEOF'
#!/bin/sh
# Connect stdin/stdout/stderr to the console device.
# Required because procd's "respawn" action (unlike "askconsole") does not
# set up a controlling terminal for the process.
exec </dev/console >/dev/console 2>&1

# Suppress kernel messages on the serial console — printk writes directly
# to the UART and corrupts terminal I/O (echo, input) for interactive use.
dmesg -n 1

# Determine the boot block device from root= in /proc/cmdline
boot_part=$(cat /proc/cmdline | tr ' ' '\n' | sed -n 's|^root=/dev/||p')
case "$boot_part" in
    mmcblk*p[0-9]*) boot_dev="${boot_part%p[0-9]*}" ;;
    sd*[0-9]*)      boot_dev=$(echo "$boot_part" | sed 's/[0-9]*$//') ;;
    *)              boot_dev="" ;;
esac

# Check device type via sysfs: eMMC reports "MMC", SD cards report "SD"
boot_type=""
[ -n "$boot_dev" ] && [ -f "/sys/block/$boot_dev/device/type" ] && \
    boot_type=$(cat "/sys/block/$boot_dev/device/type")

if [ "$boot_type" != "MMC" ]; then
    # Booted from removable media — setup wizard mode.
    echo ""
    echo "========================================"
    echo "   StartWRT Setup Mode"
    echo "========================================"
    echo ""
    echo "Connect to WiFi 'StartWRT' to run the setup wizard."
    echo "If WiFi is not broadcasting, the board's EEPROM has no"
    echo "WiFi password — connect via ethernet to run the wizard."
    echo ""
    echo "Log in below for advanced options."
    echo ""
fi

while :; do
    /bin/login
done
SERIALEOF
chmod +x "${FILES_DIR}/usr/sbin/startwrt-serial"

# Override inittab to use respawnlate for the serial dispatcher.
# respawnlate runs in STATE_RUNNING (after sysinit completes), so hostname,
# ubus, and all init.d services are available before startwrt-serial starts.
# It also auto-starts without requiring Enter (unlike askconsole). askfirst on
# an explicit ttyS0 doesn't work on this hardware — Enter input is never
# received. procd never restarts this entry and sysupgrade keeps /etc/inittab;
# startwrt-serial restarts login itself.
mkdir -p "${FILES_DIR}/etc"
cat > "${FILES_DIR}/etc/inittab" << 'INITTABEOF'
::sysinit:/etc/init.d/rcS S boot
::shutdown:/etc/init.d/rcS K shutdown
::respawnlate:/usr/sbin/startwrt-serial
INITTABEOF

# Hotplug script for remote access re-evaluation on WAN IP change
mkdir -p "${FILES_DIR}/etc/hotplug.d/iface"
cp "$PROJECT_DIR"/backend/hotplug/99-startwrt-remote-access "${FILES_DIR}/etc/hotplug.d/iface/99-startwrt-remote-access"
chmod +x "${FILES_DIR}/etc/hotplug.d/iface/99-startwrt-remote-access"
cp "$PROJECT_DIR"/backend/hotplug/99-startwrt-proxy-arp "${FILES_DIR}/etc/hotplug.d/iface/99-startwrt-proxy-arp"
chmod +x "${FILES_DIR}/etc/hotplug.d/iface/99-startwrt-proxy-arp"
cp "$PROJECT_DIR"/backend/hotplug/99-startwrt-published-ports "${FILES_DIR}/etc/hotplug.d/iface/99-startwrt-published-ports"
chmod +x "${FILES_DIR}/etc/hotplug.d/iface/99-startwrt-published-ports"
cp "$PROJECT_DIR"/backend/hotplug/99-startwrt-port-control "${FILES_DIR}/etc/hotplug.d/iface/99-startwrt-port-control"
chmod +x "${FILES_DIR}/etc/hotplug.d/iface/99-startwrt-port-control"
cp "$PROJECT_DIR"/backend/hotplug/99-startwrt-smartdns "${FILES_DIR}/etc/hotplug.d/iface/99-startwrt-smartdns"
chmod +x "${FILES_DIR}/etc/hotplug.d/iface/99-startwrt-smartdns"

# fw4 auto-includes these into `table inet fw4`. They must not go in
# /etc/nftables.d, which sysupgrade restores over the image.
mkdir -p "${FILES_DIR}/usr/share/nftables.d/table-pre"
for f in "$PROJECT_DIR"/backend/nftables/*.nft; do
    cp "$f" "${FILES_DIR}/usr/share/nftables.d/table-pre/$(basename "$f")"
done

# fw4 auto-includes these at the top level, outside `table inet fw4`.
mkdir -p "${FILES_DIR}/usr/share/nftables.d/ruleset-pre"
for f in "$PROJECT_DIR"/backend/nftables/ruleset-pre/*.nft; do
    cp "$f" "${FILES_DIR}/usr/share/nftables.d/ruleset-pre/$(basename "$f")"
done

# fw4 auto-includes these at the top of the fw4 chain their directory names.
for f in "$PROJECT_DIR"/backend/nftables/chain-pre/*/*.nft; do
    chain=$(basename "$(dirname "$f")")
    mkdir -p "${FILES_DIR}/usr/share/nftables.d/chain-pre/$chain"
    cp "$f" "${FILES_DIR}/usr/share/nftables.d/chain-pre/$chain/$(basename "$f")"
done

# Runs one-time upgrade migrations after uci-defaults and before network.
# reload_config notifies the services already running of what they changed.
cat > "${FILES_DIR}/etc/init.d/startwrt-migrate" << 'MIGRATEEOF'
#!/bin/sh /etc/rc.common

START=15

start() {
    /usr/bin/startwrt-cli migrate 2>&1 | logger -t startwrt-migrate
    /sbin/reload_config
}
MIGRATEEOF
chmod +x "${FILES_DIR}/etc/init.d/startwrt-migrate"

# An access point boots dark: radios and access ports stay down until the
# daemon has confirmed its settings with the main router.
cat > "${FILES_DIR}/etc/init.d/startwrt-access-point" << 'APEOF'
#!/bin/sh /etc/rc.common

START=16

start() {
    /usr/bin/startwrt-cli access-point-boot 2>&1 | logger -t startwrt-access-point
}
APEOF
chmod +x "${FILES_DIR}/etc/init.d/startwrt-access-point"

# sysupgrade keep.d — additional files to include in config backups
mkdir -p "${FILES_DIR}/lib/upgrade/keep.d"
cat > "${FILES_DIR}/lib/upgrade/keep.d/startwrt" << 'KEEPEOF'
/etc/ssl/certs/startwrt-ca.pem
/etc/ssl/certs/startwrt-int.pem
/etc/ssl/private/startwrt-ca.key
/etc/ssl/private/startwrt-int.key
/etc/startwrt/certs/
/etc/nlbwmon/data/
/etc/startwrt/pending-update
/etc/startwrt/migrations
/etc/startwrt/auth.db
# Persistent device-identity cache (hostnames + DHCP fingerprints). Written
# atomically (temp + rename), so a live `sysupgrade --create-backup` always
# captures one complete JSON document.
/etc/startwrt/device_names.json
# dnsmasq dhcp-script hook (fingerprint capture). The daemon rewrites it every
# boot regardless; keeping it just spares one dnsmasq reload after sysupgrade.
/etc/startwrt/dhcp-fingerprint.sh
# Per-device IPv6 address history (same atomic-write pattern) — the stability
# evidence the ipv6_tracker's election needs across reboots — and the history
# earlier releases kept under bare addresses, which a downgrade reads.
/etc/startwrt/ipv6_addresses.json
/etc/startwrt/ipv6_neighbors.json
# The persistent system log (system.log_file) and its rotated half.
/var/log/
# Router role. Absent, load_role() reads as a main router, so an access point
# that updated would boot as a main router and start serving its own LAN.
/etc/startwrt/role.json
# A stickerless access point keeps the credential first shown at setup.
/etc/startwrt/adoption-code.json
# Adopted access points. The main router is the only holder of these records;
# losing them orphans every access point from the authoritative side.
/etc/startwrt/access-points.json
# The main router's sync generation. Lost, it restarts at one and every access
# point refuses the payload as older than what it applied.
/etc/startwrt/sync.json
# An access point's last payload, which it writes back when it resumes serving.
/etc/startwrt/ap-payload.json
# The router advertisements an access point's guard forwards, from that payload.
/etc/startwrt/ap-ra-allow
KEEPEOF

echo "==> Staging complete."
