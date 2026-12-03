#!/usr/bin/env bash
set -euo pipefail

TEST_DIR=$(mktemp -d)
trap 'rm -rf -- "$TEST_DIR"' EXIT
RIG_DIR=$TEST_DIR/rig
RIG_RUN=$TEST_DIR/run
source "$(dirname "${BASH_SOURCE[0]}")/rig.sh"
mkdir -p "$RIG_DIR" "$RIG_RUN"

with_remote_access_closed() (
	running() { [ ! -e "$RIG_RUN/powered-off" ]; }
	wan_addr() { echo 192.0.2.5; }
	router_ssh() {
		[ "$*" = '192.0.2.5 3022 poweroff' ] || return 1
		touch "$RIG_RUN/powered-off"
	}
	wait_stopped() { ! running || die "management SSH did not power off the guest"; }
	touch "$RIG_KEY"
	echo 3022 >"$MGMT_PORT_FILE"
	cmd_stop
	[ -f "$RIG_RUN/powered-off" ]
)

reboot_after_relay_drains() (
	local_boots=0
	load_kernel() { echo /dev/mmcblk0p6; }
	qemu_args() { :; }
	qemu-system-riscv64() { :; }
	listen_events() {
		local reason=guest-shutdown
		local_boots=$((local_boots + 1))
		[ "$local_boots" != 1 ] || reason=guest-reset
		: >"$EVENTS_LOG"
		(
			sleep 0.1
			printf '{"event":"SHUTDOWN","data":{"reason":"%s"}}\n' "$reason" >"$EVENTS_LOG"
		) &
		EVENTS_PID=$!
	}
	supervise
	[ "$local_boots" = 2 ]
)

oversized_images_leave_media_intact() (
	local_image=$TEST_DIR/large.img
	truncate -s 2048 "$local_image"
	printf 'old eMMC' >"$EMMC"
	printf 'old SD' >"$SD"
	EMMC_SIZE=1K SD_SIZE=1K
	if cmd_install "$local_image"; then die "oversized eMMC image accepted"; fi
	if cmd_sd insert "$local_image"; then die "oversized SD image accepted"; fi
	[ "$(<"$EMMC")" = 'old eMMC' ]
	[ "$(<"$SD")" = 'old SD' ]
)

gpt_partition_with_empty_slot() (
	image=$TEST_DIR/gpt.img
	node - "$image" <<'JS'
const fs = require('node:fs')
const disk = Buffer.alloc(4096 + 16 * 512)
const header = 4096 + 512
const secondEntry = 4096 + 2 * 512 + 128

disk.write('EFI PART', header)
disk.writeBigUInt64LE(2n, header + 72)
disk.writeUInt32LE(2, header + 80)
disk.writeUInt32LE(128, header + 84)
disk[secondEntry] = 1
disk.writeBigUInt64LE(12n, secondEntry + 32)
disk.write('rootfs', secondEntry + 56, 'utf16le')
fs.writeFileSync(process.argv[2], disk)
JS
	[ "$(partition_number "$image" 4096 rootfs)" = 2 ]
	[ "$(partition_offset "$image" 4096 rootfs)" = 10240 ]
)

incus_exec_preserves_command_options() (
	incus() { printf '%s\n' "$@"; }
	export -f incus
	expected=$(printf '%s\n' --project bench exec remote:tester -- my-command --project app)
	[ "$(bash "$HERE/incus-rig.sh" exec tester --project bench --remote remote -- my-command --project app)" = "$expected" ]
)

with_remote_access_closed
reboot_after_relay_drains
oversized_images_leave_media_intact
gpt_partition_with_empty_slot
incus_exec_preserves_command_options
