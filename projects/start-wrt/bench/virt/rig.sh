#!/usr/bin/env bash
# Runs a StartWRT image on an emulated K1-class machine (QEMU riscv64 `virt`).
# Runs as root inside the rig: a container or host whose network namespace it owns.

set -euo pipefail
umask 077

RIG_DIR=${RIG_DIR:-/var/lib/startwrt-rig}
RIG_RUN=${RIG_RUN:-/run/startwrt-rig}
HERE=$(dirname "$(realpath "${BASH_SOURCE[0]}")")
RIG_SMP=${RIG_SMP:-4}
RIG_MEM=${RIG_MEM:-4G}
EMMC_SIZE=${EMMC_SIZE:-16G}
SD_SIZE=${SD_SIZE:-8G}
BOOT_PART_SIZE=${BOOT_PART_SIZE:-4M}
SIM_WAN_V4=${SIM_WAN_V4:-10.231.0}
SIM_WAN_V6=${SIM_WAN_V6:-fd00:231::}

# The K1's X60 cores: RVA22 with V (VLEN 256) and the extensions zigcc-k1.sh targets, without the
# profile's Zfhmin, which verify-isa.sh bans.
K1_CPU=rva22s64,v=true,vlen=256,zawrs=true,zihintntl=true,zkt=true,zbc=true,zfhmin=false
# Mirrors the bootargs the SpacemiT U-Boot env builds (env_k1-x.txt, k1-x.env), with the virtio console hvc0 for ttyS0.
BOOTARGS_COMMON="earlycon=sbi console=hvc0 loglevel=8 clk_ignore_unused rdinit=/init workqueue.default_affinity_scope=system"
# PCI slots fix the guest's device order: eth0 LAN, eth1 WAN, mmc0 eMMC, mmc1 microSD, hvc0.
# Every SDHCI bus is named sd-bus; each card takes the first free one, in argument order.
PCI_LAN=0x2
PCI_WAN=0x3
PCI_EMMC=0x4
PCI_SD=0x5
PCI_CONSOLE=0x6
TAP_LAN=wrt-lan-tap
TAP_WAN=wrt-wan-tap
BR_LAN=wrt-lan
BR_WAN=wrt-wan

EMMC=$RIG_DIR/emmc.img
SD=$RIG_DIR/sd.img
CONF=$RIG_DIR/rig.conf
CONSOLE_SOCK=$RIG_RUN/console.sock
CONSOLE_LOG=$RIG_DIR/console.log
QMP_SOCK=$RIG_RUN/qmp.sock
EVENTS_SOCK=$RIG_RUN/events.sock
EVENTS_LOG=$RIG_DIR/events.log
SUPERVISOR_PID=$RIG_RUN/supervisor.pid
QEMU_PID=$RIG_RUN/qemu.pid
DNSMASQ_PID=$RIG_RUN/dnsmasq.pid
STOPPING=$RIG_RUN/stopping
EVENTS_PID=''
SNAPSHOT_DIR=$RIG_DIR/snapshots
WAN_ADDR_FILE=$RIG_DIR/wan-addr
MGMT_PORT_FILE=$RIG_DIR/mgmt-port
RIG_KEY=$RIG_DIR/rig-key
RIG_KNOWN_HOSTS=$RIG_DIR/router-known-hosts
MGMT_SCRIPT=${MGMT_SCRIPT:-$HERE/../mgmt-install.sh}

usage() {
	cat <<'EOF'
Usage: rig.sh <command> [args]

  deps                              check the tools the rig needs
  install <sdcard.img[.gz]>         write an image onto a fresh eMMC, as the setup wizard's flash does,
                                    and eject the microSD: the router boots installed, with no password
  sd insert <sdcard.img[.gz]>       insert a microSD holding an image; the router boots it in setup mode
  sd eject                          remove the microSD; the router boots the eMMC
  start [--wan sim|uplink:IFACE] [--lan-uplink IFACE]
                                    start the router; sim (default) runs an upstream DHCP/RA/NAT network
                                    in the rig, uplink bridges the router's WAN onto IFACE
                                    without options, the options of the last start
  enable                            start the stopped router with its last options, now and whenever the
                                    rig boots, as a systemd unit that stops it cleanly at shutdown
  stop                              power off through the provisioned management SSH port, else try
                                    port 22; kill QEMU if the router does not stop
  status                            whether the router runs, and its WAN address when known
  console log [lines]               print the tail of the console log (default 100)
  console size                      print the console log's size in bytes
  console since <bytes>             print the console log after a byte offset
  console send <line>               type one line at the console
  console type                      type one line read from stdin at the console
  console wait <bytes> <regex> [timeout]
                                    print the console log after a byte offset once it matches a regex
  provision --password-file F|- [--authorized-keys F] [--remote-access MODE] [--mgmt-port P]
                                    on a router booted fresh from eMMC: log in at the console, set the
                                    admin password, add SSH keys and the rig's own, set Remote Access
                                    (default behind-nat), and use port 22 to install --mgmt-port
  snapshot save|restore|delete <label>, snapshot list
                                    copy the stopped router's disks and management endpoint
  wan-addr [--wait SECONDS]         print the router's WAN IPv4 address: the rig's DHCP lease in sim
                                    mode, the address provisioning recorded in uplink mode
  wait-management [SECONDS]       print the WAN address once management SSH accepts the rig key

Environment: RIG_DIR, RIG_RUN, RIG_SMP, RIG_MEM, EMMC_SIZE, SD_SIZE, BOOT_PART_SIZE, SIM_WAN_V4, SIM_WAN_V6
EOF
}

die() {
	echo "rig: $*" >&2
	exit 1
}

bytes() { numfmt --from=iec "$1"; }

card_bytes() {
	local size
	size=$(bytes "$1")
	((size >= 512 && (size & (size - 1)) == 0)) || die "card size $1 must be a power of two in bytes"
	echo "$size"
}

running() { [ -f "$SUPERVISOR_PID" ] && kill -0 "$(cat "$SUPERVISOR_PID")" 2>/dev/null; }

require_stopped() { ! running || die "router is running (rig.sh stop)"; }

cmd_deps() {
	local missing=0 t
	for t in qemu-system-riscv64 qemu-img dumpimage mcopy node sfdisk jq socat ip bridge dnsmasq nft numfmt; do
		if command -v "$t" >/dev/null; then echo "  ok    $t"; else
			echo "  FAIL  $t"
			missing=1
		fi
	done
	local qemu_major
	qemu_major=$(qemu-system-riscv64 --version 2>/dev/null | sed -n 's/^QEMU emulator version \([0-9]*\).*/\1/p') || qemu_major=''
	if [ "${qemu_major:-0}" -ge 11 ]; then echo "  ok    QEMU $qemu_major"; else
		echo "  FAIL  QEMU ${qemu_major:-?}: 11 or later creates an eMMC device (Debian 13: trixie-backports)"
		missing=1
	fi
	if [ -c /dev/net/tun ]; then echo "  ok    /dev/net/tun"; else
		echo "  FAIL  /dev/net/tun"
		missing=1
	fi
	[ "$missing" = 0 ] || die "missing dependencies (Debian: qemu-system-riscv from trixie-backports, qemu-utils u-boot-tools mtools nodejs fdisk jq socat iproute2 dnsmasq-base nftables)"
}

partition_number() { node "$HERE/gpt.mjs" "$1" "$2" "$3" number; }
partition_offset() { node "$HERE/gpt.mjs" "$1" "$2" "$3" offset; }

# Byte offset of the user area in the eMMC backing file: QEMU stores boot0 and boot1 first.
emmc_user_offset() { echo $((2 * $(bytes "$BOOT_PART_SIZE"))); }

unpack_image() {
	local src=$1 dest=$2
	[ -f "$src" ] || die "no image at $src"
	case $src in
	*.gz) gzip -dc "$src" >"$dest" ;;
	*) cp --sparse=always "$src" "$dest" ;;
	esac
}

prepare_image() {
	local src=$1 dest=$2 capacity=$3
	unpack_image "$src" "$dest"
	[ "$(stat -c %s "$dest")" -le "$capacity" ] || die "image exceeds card capacity ($capacity bytes)"
	truncate -s "$capacity" "$dest"
}

cmd_install() (
	local src=${1:?image required} stage user_off capacity overlay disk
	require_stopped
	install -d -m 0700 "$RIG_DIR"
	stage=$(mktemp -d "$RIG_DIR/.install.XXXXXX")
	trap 'rm -f -- "$stage/user.img" "$stage/emmc.img"; rmdir -- "$stage"' EXIT
	capacity=$(card_bytes "$EMMC_SIZE")
	prepare_image "$src" "$stage/user.img" "$capacity"
	overlay=$(partition_number "$stage/user.img" 0 rootfs_data)
	sfdisk -q --no-reread --no-tell-kernel --wipe never --wipe-partitions never \
		-N "$overlay" "$stage/user.img" <<<'size=+'
	user_off=$(emmc_user_offset)
	disk=$stage/emmc.img
	truncate -s "$((user_off + capacity))" "$disk"
	qemu-img convert -f raw -n --target-is-zero --target-image-opts "$stage/user.img" \
		"driver=raw,offset=$user_off,file.driver=file,file.filename=${disk//,/,,}"
	mv -fT -- "$disk" "$EMMC"
	rm -f -- "$SD" "$MGMT_PORT_FILE" "$WAN_ADDR_FILE" "$RIG_KNOWN_HOSTS"
	: >"$CONSOLE_LOG"
	echo "installed $(basename "$src") on eMMC ($EMMC_SIZE); microSD ejected"
)

cmd_sd_insert() (
	local src=${1:?image required} image capacity
	require_stopped
	install -d -m 0700 "$RIG_DIR"
	image=$(mktemp "$RIG_DIR/.sd.XXXXXX")
	trap 'rm -f -- "$image"' EXIT
	capacity=$(card_bytes "$SD_SIZE")
	prepare_image "$src" "$image" "$capacity"
	mv -fT -- "$image" "$SD"
	echo "microSD inserted: $(basename "$src") ($SD_SIZE)"
)

cmd_sd() {
	case ${1:-} in
	insert) cmd_sd_insert "${2:-}" ;;
	eject)
		require_stopped
		rm -f "$SD"
		echo "microSD ejected"
		;;
	*) die "sd needs insert or eject" ;;
	esac
}

# The disk the K1 BootROM would pick: microSD when inserted, else eMMC.
boot_media() { if [ -f "$SD" ]; then echo sd; else echo emmc; fi; }

# Loads the kernel from the boot media's bootfs, as U-Boot does, and prints the bootargs root=.
load_kernel() {
	local media disk base bootfs root_part dev
	media=$(boot_media)
	case $media in
	sd) disk=$SD base=0 dev=mmcblk1 ;;
	emmc) disk=$EMMC base=$(emmc_user_offset) dev=mmcblk0 ;;
	esac
	[ -f "$disk" ] || die "no $media image (rig.sh install)"
	bootfs=$(partition_offset "$disk" "$base" bootfs) || return
	root_part=$(partition_number "$disk" "$base" rootfs) || return
	rm -f "$RIG_DIR/Image.itb" "$RIG_DIR/Image" || return
	mcopy -n -i "$disk@@$bootfs" ::Image.itb "$RIG_DIR/Image.itb" || return
	dumpimage -T flat_dt -p 0 -o "$RIG_DIR/Image" "$RIG_DIR/Image.itb" >/dev/null || return
	echo "/dev/${dev}p$root_part"
}

mac_for() { echo "$1" | md5sum | sed 's/^\(..\)\(..\)\(..\)\(..\).*/52:54:\1:\2:\3:\4/'; }

# Unique per rig, so copies of one rig on a shared uplink never share a router MAC.
router_mac() {
	local id
	id=$(cat "/sys/class/net/$(ip route show default | awk '{ print $5; exit }')/address" 2>/dev/null || hostname)
	mac_for "$id-$1"
}

reset_network() {
	local br pid
	for br in "$BR_LAN" "$BR_WAN"; do
		if ip link show "$br" >/dev/null 2>&1; then ip link del "$br" type bridge; fi
	done
	if [ -f "$DNSMASQ_PID" ]; then
		pid=$(<"$DNSMASQ_PID")
		if [ "$(cat "/proc/$pid/comm" 2>/dev/null || true)" = dnsmasq ]; then
			kill "$pid" 2>/dev/null || true
			timeout 5 tail --pid="$pid" -f /dev/null || die "simulated WAN DHCP server did not stop"
		fi
		rm -f "$DNSMASQ_PID"
	fi
	if nft list table ip startwrt-rig >/dev/null 2>&1; then nft delete table ip startwrt-rig; fi
}

net_up() {
	local wan=$1 lan_uplink=$2
	case $wan in
	sim) ;;
	uplink:*) ip link show "${wan#uplink:}" >/dev/null ;;
	*) die "unknown --wan $wan" ;;
	esac
	[ -z "$lan_uplink" ] || ip link show "$lan_uplink" >/dev/null
	# A bridged uplink must not inherit the simulated DHCP server or router advertisements.
	reset_network
	ip link add "$BR_LAN" type bridge
	ip link add "$BR_WAN" type bridge
	# The router's VLAN tags cross the LAN bridge unchanged.
	ip link set "$BR_LAN" type bridge vlan_filtering 0
	for t in "$TAP_LAN:$BR_LAN" "$TAP_WAN:$BR_WAN"; do
		ip link show "${t%%:*}" >/dev/null 2>&1 || ip tuntap add dev "${t%%:*}" mode tap
		ip link set "${t%%:*}" master "${t##*:}" up
	done
	if [ -n "$lan_uplink" ]; then
		ip link set "$lan_uplink" master "$BR_LAN" up
	fi
	ip link set "$BR_LAN" up
	ip link set "$BR_WAN" up
	case $wan in
	sim) sim_wan_up ;;
	uplink:*) ip link set "${wan#uplink:}" master "$BR_WAN" up ;;
	esac
}

sim_wan_up() {
	ip addr replace "$SIM_WAN_V4.1/24" dev "$BR_WAN"
	ip -6 addr replace "${SIM_WAN_V6}1/64" dev "$BR_WAN" nodad
	sysctl -qw net.ipv4.ip_forward=1
	sysctl -qw net.ipv6.conf.all.forwarding=1
	nft -f - <<EOF
table ip startwrt-rig {
	chain postrouting {
		type nat hook postrouting priority srcnat;
		ip saddr $SIM_WAN_V4.0/24 oifname != "$BR_WAN" masquerade
	}
}
EOF
	dnsmasq --interface="$BR_WAN" --bind-interfaces --except-interface=lo \
		--dhcp-range="$SIM_WAN_V4.100,$SIM_WAN_V4.199,12h" --dhcp-host="$(router_mac wan),$SIM_WAN_V4.2" \
		--dhcp-range="${SIM_WAN_V6},ra-stateless,64" --enable-ra \
		--dhcp-leasefile="$RIG_DIR/dnsmasq.leases" --pid-file="$DNSMASQ_PID" \
		--log-facility="$RIG_DIR/dnsmasq.log"
}

qemu_args() {
	local root=$1
	local -a a=(
		-M virt -cpu "$K1_CPU" -smp "$RIG_SMP" -m "$RIG_MEM"
		-bios default -kernel "$RIG_DIR/Image" -append "$BOOTARGS_COMMON root=$root rootwait"
		-display none -action reboot=shutdown
		-chardev "file,id=uart,path=$CONSOLE_LOG,append=on"
		-serial chardev:uart
		-chardev "socket,id=con,path=$CONSOLE_SOCK,server=on,wait=off,logfile=$CONSOLE_LOG,logappend=on"
		-device "virtio-serial-pci,addr=$PCI_CONSOLE"
		-device "virtconsole,chardev=con"
		-qmp "unix:$QMP_SOCK,server=on,wait=off"
		-chardev "socket,id=events,path=$EVENTS_SOCK"
		-object "monitor-qmp,id=events-monitor,chardev=events"
		-device virtio-rng-pci
		-netdev "tap,id=lan,ifname=$TAP_LAN,script=no,downscript=no"
		-device "virtio-net-pci,netdev=lan,addr=$PCI_LAN,mac=$(router_mac lan),romfile="
		-netdev "tap,id=wan,ifname=$TAP_WAN,script=no,downscript=no"
		-device "virtio-net-pci,netdev=wan,addr=$PCI_WAN,mac=$(router_mac wan),romfile="
		-drive "if=none,id=emmc,file=$EMMC,format=raw"
		-device "sdhci-pci,id=emmc-host,addr=$PCI_EMMC"
		-device "emmc,drive=emmc,boot-partition-size=$(bytes "$BOOT_PART_SIZE")"
	)
	if [ -f "$SD" ]; then
		a+=(
			-drive "if=none,id=sd,file=$SD,format=raw"
			-device "sdhci-pci,id=sd-host,addr=$PCI_SD"
			-device "sd-card,drive=sd"
		)
	fi
	printf '%s\n' "${a[@]}"
}

# Records QEMU's QMP events for one boot; QEMU connects to it as a client.
listen_events() {
	rm -f "$EVENTS_SOCK" "$EVENTS_LOG"
	echo '{"execute":"qmp_capabilities"}' >"$RIG_DIR/qmp-hello"
	(
		cd "$RIG_DIR"
		exec socat -t2 "UNIX-LISTEN:$EVENTS_SOCK,unlink-early,accept-timeout=30" 'SYSTEM:cat qmp-hello; exec cat >events.log'
	) &
	EVENTS_PID=$!
	local tries=50
	until [ -S "$EVENTS_SOCK" ] || [ "$tries" = 0 ]; do
		tries=$((tries - 1))
		sleep 0.1
	done
	[ -S "$EVENTS_SOCK" ] || die "QMP event listener did not start"
}

shutdown_reason() {
	jq -sr 'map(select(.event == "SHUTDOWN")) | last | .data.reason // empty' "$EVENTS_LOG"
}

supervisor_cleanup() {
	if [ -n "$EVENTS_PID" ]; then kill "$EVENTS_PID" 2>/dev/null || true; fi
	rm -f "$SUPERVISOR_PID" "$QEMU_PID"
}

# Boots until the router powers off or `stop`; a guest reboot reloads the kernel from the boot media.
supervise() {
	local root status reason
	local -a args
	trap supervisor_cleanup EXIT
	while [ ! -f "$STOPPING" ]; do
		root=$(load_kernel)
		printf '\n[rig] booting %s, root=%s\n' "$(boot_media)" "$root" >>"$CONSOLE_LOG"
		mapfile -t args < <(qemu_args "$root")
		listen_events
		[ ! -f "$STOPPING" ] || return 0
		qemu-system-riscv64 "${args[@]}" -pidfile "$QEMU_PID" &
		wait $! && status=0 || status=$?
		rm -f "$QEMU_PID"
		[ "$status" = 0 ] || {
			printf '\n[rig] qemu exited %s\n' "$status" >>"$CONSOLE_LOG"
			return "$status"
		}
		# The relay may still be writing the shutdown event after QEMU exits.
		wait "$EVENTS_PID" || true
		EVENTS_PID=''
		[ -f "$STOPPING" ] && return 0
		reason=$(shutdown_reason) || reason=''
		[ "$reason" = guest-reset ] || {
			printf '\n[rig] router powered off (%s)\n' "${reason:-unknown}" >>"$CONSOLE_LOG"
			return 0
		}
	done
}

cmd_start() {
	local wan=sim lan_uplink=''
	if [ $# = 0 ] && [ -f "$CONF" ]; then
		# shellcheck disable=SC1090
		. "$CONF"
		# shellcheck disable=SC2153
		wan=$WAN lan_uplink=$LAN_UPLINK
	fi
	while [ $# -gt 0 ]; do
		case $1 in
		--wan)
			wan=$2
			shift 2
			;;
		--lan-uplink)
			lan_uplink=$2
			shift 2
			;;
		*) die "unknown start option $1" ;;
		esac
	done
	running && die "router already running"
	[ -f "$EMMC" ] || die "no eMMC image (rig.sh install <sdcard.img>)"
	install -d -m 0700 "$RIG_DIR" "$RIG_RUN"
	net_up "$wan" "$lan_uplink"
	printf 'WAN=%q\nLAN_UPLINK=%q\n' "$wan" "$lan_uplink" >"$CONF"
	rm -f "$STOPPING"
	setsid "$0" _supervise </dev/null >>"$RIG_DIR/supervisor.log" 2>&1 &
	echo $! >"$SUPERVISOR_PID"
	sleep 1
	running || die "supervisor exited at once; see $RIG_DIR/supervisor.log"
	echo "router starting from $(boot_media); console log $CONSOLE_LOG"
}

# Starts the router with its last options whenever the rig boots.
cmd_enable() {
	command -v systemctl >/dev/null || die "enable needs systemd"
	[ -f "$CONF" ] || die "start the router once first; enable reuses its options"
	require_stopped
	cat >/etc/systemd/system/startwrt-rig.service <<EOF
[Unit]
Description=StartWRT router (rig.sh)
Wants=network-online.target
After=network-online.target

[Service]
Type=forking
PIDFile=$SUPERVISOR_PID
Environment="RIG_DIR=$RIG_DIR" "RIG_RUN=$RIG_RUN" "RIG_SMP=$RIG_SMP" "RIG_MEM=$RIG_MEM"
Environment="BOOT_PART_SIZE=$BOOT_PART_SIZE" "SIM_WAN_V4=$SIM_WAN_V4" "SIM_WAN_V6=$SIM_WAN_V6"
ExecStart=$(realpath "$0") start
ExecStop=$(realpath "$0") stop
TimeoutStopSec=180s

[Install]
WantedBy=multi-user.target
EOF
	systemctl daemon-reload
	systemctl enable --now startwrt-rig.service
	echo "router started, and starts with the rig: $(tr '\n' ' ' <"$CONF")"
}

wait_stopped() {
	local tries=$(($1 * 5))
	while running && [ "$tries" -gt 0 ]; do
		tries=$((tries - 1))
		sleep 0.2
	done
	! running
}

# The provisioned management port is independent of Remote Access.
cmd_stop() {
	running || {
		echo "router not running"
		return
	}
	local wan port=22 how="powered off"
	wan=$(wan_addr) || wan=''
	if [ -r "$MGMT_PORT_FILE" ]; then port=$(<"$MGMT_PORT_FILE"); fi
	if [ -n "$wan" ] && [ -f "$RIG_KEY" ]; then
		if ! router_ssh "$wan" "$port" poweroff >/dev/null 2>&1 && [ "$port" != 22 ]; then
			router_ssh "$wan" 22 poweroff >/dev/null 2>&1 || true
		fi
	fi
	if ! wait_stopped 120; then
		how="killed: its unsynced writes are lost"
		touch "$STOPPING"
		[ -f "$QEMU_PID" ] && kill "$(cat "$QEMU_PID")" 2>/dev/null || true
		wait_stopped 10 || die "supervisor did not stop"
	fi
	rm -f "$STOPPING"
	echo "router stopped ($how)"
}

# The rig's own lease in sim mode; in uplink mode, the address provisioning recorded.
wan_addr() {
	# shellcheck disable=SC1090
	. "$CONF"
	if [ "$WAN" = sim ]; then
		if [ -r "$RIG_DIR/dnsmasq.leases" ]; then
			awk -v m="$(router_mac wan)" '$2 == m { print $3 }' "$RIG_DIR/dnsmasq.leases" | tail -1
		fi
	else
		cat "$WAN_ADDR_FILE" 2>/dev/null || true
	fi
}

cmd_wan_addr() {
	local timeout=0 addr start=$SECONDS
	[ "${1:-}" != --wait ] || timeout=${2:?timeout required}
	[ -f "$CONF" ] || die "router never started"
	until addr=$(wan_addr) && [ -n "$addr" ]; do
		((SECONDS - start < timeout)) || die "no WAN address known"
		sleep 2
	done
	echo "$addr"
}

cmd_wait_management() {
	local timeout=${1:-600} start=$SECONDS addr port
	[ -r "$MGMT_PORT_FILE" ] || die "no management SSH port provisioned"
	port=$(<"$MGMT_PORT_FILE")
	while running; do
		if addr=$(wan_addr) && [ -n "$addr" ] && router_ssh "$addr" "$port" true >/dev/null 2>&1; then
			printf '%s\n' "$addr"
			return
		fi
		((SECONDS - start < timeout)) || die "management SSH did not answer within ${timeout}s"
		sleep 2
	done
	die "router stopped before management SSH answered"
}

cmd_status() {
	if running; then
		local state
		state=$(qmp '{"execute":"query-status"}' 2>/dev/null | jq -r '.return.status // empty') || state=''
		echo "running: ${state:-unknown}, booted from $(boot_media)"
		echo "WAN address: $(wan_addr)"
	else
		echo "stopped"
	fi
}

qmp() {
	printf '{"execute":"qmp_capabilities"}\n%s\n' "$1" | socat -t2 - "UNIX-CONNECT:$QMP_SOCK"
}

cmd_console() {
	local sub=${1:-log}
	shift || true
	case $sub in
	log) tail -n "${1:-100}" "$CONSOLE_LOG" | tr -d '\r' ;;
	size) console_size ;;
	since) tail -c +"$((${1:?offset required} + 1))" "$CONSOLE_LOG" ;;
	send)
		console_type "$*"
		;;
	type)
		local line
		IFS= read -r line || true
		console_type "$line"
		;;
	wait)
		console_wait "${1:?offset required}" "${2:?regex required}" "${3:-180}"
		;;
	*) die "unknown console command: $sub" ;;
	esac
}

console_type() {
	running || die "router not running"
	printf '%s\r' "$1" | socat -u - "UNIX-CONNECT:$CONSOLE_SOCK"
}

# Prints the console output after a byte offset once it matches a regex; fails at the timeout.
console_wait() {
	local from=$1 regex=$2 timeout=$3 out start=$SECONDS
	until out=$(tail -c +"$((from + 1))" "$CONSOLE_LOG" | tr -d '\r') && grep -Eq -- "$regex" <<<"$out"; do
		((SECONDS - start < timeout)) || {
			echo "$out"
			return 1
		}
		sleep 0.5
	done
	echo "$out"
}

console_size() { stat -c %s "$CONSOLE_LOG" 2>/dev/null || echo 0; }

# Types a line and waits for a shell prompt after it.
console_run() {
	local from
	from=$(console_size)
	console_type "$1"
	console_wait "$from" '# *$' "${2:-60}" >/dev/null || die "console: no prompt after: $1"
}

router_ssh() {
	local wan=$1 port=$2
	shift 2
	timeout 20s ssh -i "$RIG_KEY" -o IdentitiesOnly=yes -o BatchMode=yes -o StrictHostKeyChecking=accept-new \
		-o "UserKnownHostsFile=$RIG_KNOWN_HOSTS" -o HostKeyAlias=startwrt-router \
		-o LogLevel=ERROR -o ConnectTimeout=10 -o ServerAliveInterval=5 \
		-o ServerAliveCountMax=2 -p "$port" "root@$wan" "$@"
}

provision_password() {
	local password
	[ "$1" = - ] || [ -r "$1" ] || die "provision needs --password-file"
	password=$(head -n 1 -- "$1") || return
	[ -n "$password" ] || die "provision needs a nonempty password"
	printf '%s' "$password"
}

cmd_provision() {
	local password_file='' keys_file='' remote_access=behind-nat mgmt_port='' from out password key wan
	while [ $# -gt 0 ]; do
		case $1 in
		--password-file)
			password_file=$2
			shift 2
			;;
		--authorized-keys)
			keys_file=$2
			shift 2
			;;
		--remote-access)
			remote_access=$2
			shift 2
			;;
		--mgmt-port)
			mgmt_port=$2
			shift 2
			;;
		*) die "unknown provision option $1" ;;
		esac
	done
	password=$(provision_password "$password_file") || return
	case $remote_access in
	never | behind-nat | always) ;;
	*) die "unknown Remote Access mode: $remote_access" ;;
	esac
	if [ -n "$mgmt_port" ]; then
		[ "$remote_access" != never ] || die "management install needs Remote Access on port 22"
		[ -r "$MGMT_SCRIPT" ] || die "no management script at $MGMT_SCRIPT"
	fi
	[ -f "$RIG_KEY" ] || ssh-keygen -q -t ed25519 -N '' -C startwrt-rig -f "$RIG_KEY"
	running || die "router not running"
	[ "$(boot_media)" = emmc ] || die "provision needs a router booted from eMMC"
	console_wait 0 'login: *$' "${BOOT_TIMEOUT:-900}" >/dev/null || die "no login prompt on the console"
	from=$(console_size)
	console_type root
	out=$(console_wait "$from" 'Password: *$|# *$' 30) || die "console login failed"
	grep -Eq '# *$' <<<"$out" || die "root already has a password; provision needs a fresh router"
	from=$(console_size)
	console_type 'passwd root; printf "\n__RIG_PASSWD_%s__\n" "$?"'
	console_wait "$from" '[Pp]assword: *$' 30 >/dev/null || die "passwd did not prompt"
	from=$(console_size)
	console_type "$password"
	console_wait "$from" '[Pp]assword: *$' 30 >/dev/null || die "passwd did not ask again"
	from=$(console_size)
	console_type "$password"
	out=$(console_wait "$from" '# *$' 30) || die "passwd failed"
	grep -Fxq '__RIG_PASSWD_0__' <<<"$out" || die "passwd failed"
	if [ -n "$keys_file" ]; then
		while IFS= read -r key; do
			[ -n "$key" ] || continue
			case $key in *"'"*) die "authorized key contains a quote" ;; esac
			console_run "echo '$key' >>/etc/dropbear/authorized_keys"
		done <"$keys_file"
	fi
	console_run "echo '$(cat "$RIG_KEY.pub")' >>/etc/dropbear/authorized_keys && chmod 600 /etc/dropbear/authorized_keys"
	console_run "uci set startwrt.preferences.remote_access=$remote_access && uci commit startwrt && startwrt-cli system apply-remote-access" 120
	from=$(console_size)
	console_type "until a=\$(ifstatus wan | jsonfilter -e '@[\"ipv4-address\"][0].address'); [ -n \"\$a\" ]; do sleep 2; done; echo WANADDR=\$a"
	out=$(console_wait "$from" 'WANADDR=[0-9]+\.[0-9.]+' 300) || die "router WAN got no IPv4 address"
	wan=$(grep -Eo 'WANADDR=[0-9]+\.[0-9.]+' <<<"$out" | tail -1 | cut -d= -f2)
	echo "$wan" >"$WAN_ADDR_FILE"
	console_run sync
	console_type exit
	if [ -n "$mgmt_port" ]; then
		router_ssh "$wan" 22 "sh -s $mgmt_port && sync" <"$MGMT_SCRIPT" >/dev/null || die "management port install failed"
		printf '%s\n' "$mgmt_port" >"$MGMT_PORT_FILE"
		echo "management SSH on port $mgmt_port, admitted from this rig"
	fi
	echo "provisioned: admin password set, Remote Access $remote_access"
}

cmd_snapshot() {
	local sub=${1:-list} label=${2:-} snapshot file
	local -a files=("$EMMC" "$SD" "$MGMT_PORT_FILE" "$WAN_ADDR_FILE" "$RIG_KNOWN_HOSTS")
	case $sub in
	save | restore | delete)
		case $label in
		'' | .* | *[!a-zA-Z0-9._-]*) die "invalid snapshot label: $label" ;;
		esac
		;;
	esac
	snapshot=$SNAPSHOT_DIR/$label
	case $sub in
	save)
		require_stopped
		[ -f "$EMMC" ] || die "no eMMC image"
		[ -e "$snapshot" ] && die "snapshot $label exists"
		mkdir -p "$snapshot"
		for file in "${files[@]}"; do
			[ ! -f "$file" ] || cp --reflink=auto --sparse=always "$file" "$snapshot/"
		done
		echo "saved $label"
		;;
	restore)
		require_stopped
		[ -f "$snapshot/${EMMC##*/}" ] || die "no eMMC image in snapshot $label"
		for file in "${files[@]}"; do
			if [ -f "$snapshot/${file##*/}" ]; then
				cp --reflink=auto --sparse=always "$snapshot/${file##*/}" "$file"
			else
				rm -f -- "$file"
			fi
		done
		: >"$CONSOLE_LOG"
		echo "restored $label"
		;;
	delete) rm -rf -- "$snapshot" ;;
	list) ls -1t "$SNAPSHOT_DIR" 2>/dev/null || true ;;
	*) die "unknown snapshot command: $sub" ;;
	esac
}

main() {
	local cmd=${1:-}
	shift || true
	case $cmd in
	deps) cmd_deps ;;
	install) cmd_install "$@" ;;
	sd) cmd_sd "$@" ;;
	start) cmd_start "$@" ;;
	stop) cmd_stop ;;
	enable) cmd_enable ;;
	status) cmd_status ;;
	console) cmd_console "$@" ;;
	snapshot) cmd_snapshot "$@" ;;
	provision) cmd_provision "$@" ;;
	wan-addr) cmd_wan_addr "$@" ;;
	wait-management) cmd_wait_management "$@" ;;
	_supervise) supervise ;;
	-h | --help | help | "") usage ;;
	*)
		usage >&2
		exit 2
		;;
	esac
}

# One line: a supervisor outlives edits to this file, and bash reads a script as it runs.
if [[ ${BASH_SOURCE[0]} == "$0" ]]; then main "$@"; exit; fi
