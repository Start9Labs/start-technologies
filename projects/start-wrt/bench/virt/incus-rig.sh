#!/usr/bin/env bash
# Creates a virtual bench in an Incus container: a rig running rig.sh, with a provisioned router.

set -euo pipefail

RIG_IMAGE=${RIG_IMAGE:-images:debian/13}
RIG_PACKAGES="qemu-utils u-boot-tools mtools nodejs fdisk jq socat iproute2 dnsmasq-base nftables openssh-server curl"
RIG_DIR=/var/lib/startwrt-rig
MGMT_PORT=${MGMT_PORT:-2222}
HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)

usage() {
	cat <<'EOF'
Usage: incus-rig.sh <command> [args]

  create <name> --image <sdcard.img[.gz]> --password-file F --authorized-keys F
         [--remote R] [--project P] [--profile P] [--storage S] [--wan sim|uplink] [--network N]
                        launch a rig container, install the image on its emulated eMMC, provision
                        the router, save the "baseline" snapshot, start the router with the
                        container, and print SSH config for bench.sh. --wan sim (default) keeps
                        the WAN inside the rig, which is then the WAN-side client. --wan uplink
                        joins the router's WAN to network N (default: the network of the
                        profile's eth0), so hosts on N are its WAN side; a copy of such a rig
                        leases a new WAN address that wan-addr does not track.
  delete <name> [--remote R] [--project P]
  exec <name> [--remote R] [--project P] -- <cmd...>
                        run a command in the rig, e.g. startwrt-rig status

The router's admin password comes from --password-file; the keys in --authorized-keys admit
SSH to both the rig and the router.
EOF
}

die() {
	echo "incus-rig: $*" >&2
	exit 1
}

REMOTE='' PROJECT=''
target() { echo "${REMOTE:+$REMOTE:}$1"; }
inc() { incus ${PROJECT:+--project "$PROJECT"} "$@"; }
in_rig() {
	local name=$1
	shift
	inc exec "$(target "$name")" -- "$@"
}

parse_common() {
	REST=()
	while [ $# -gt 0 ]; do
		case $1 in
		--remote)
			REMOTE=$2
			shift 2
			;;
		--project)
			PROJECT=$2
			shift 2
			;;
		--)
			REST+=("$@")
			break
			;;
		*)
			REST+=("$1")
			shift
			;;
		esac
	done
}

cmd_create() {
	local name='' image='' password_file='' keys_file='' network='' wan=sim profile='' storage=''
	local -a launch=()
	parse_common "$@"
	set -- "${REST[@]}"
	name=${1:?name required}
	shift
	while [ $# -gt 0 ]; do
		case $1 in
		--image) image=$2 ;;
		--password-file) password_file=$2 ;;
		--authorized-keys) keys_file=$2 ;;
		--network) network=$2 ;;
		--wan) wan=$2 ;;
		--profile) profile=$2 ;;
		--storage) storage=$2 ;;
		*) die "unknown create option $1" ;;
		esac
		shift 2
	done
	[ -f "$image" ] || die "--image must name an sdcard image"
	[ -r "$password_file" ] || die "--password-file must name a readable file"
	[ "$(stat -c %a "$password_file")" = 600 ] || die "$password_file must be mode 600"
	[ -r "$keys_file" ] || die "--authorized-keys must name a readable file"
	case $wan in uplink | sim) ;; *) die "--wan must be uplink or sim" ;; esac

	echo "==> launching $(target "$name") from $RIG_IMAGE"
	[ -z "$profile" ] || launch+=(--profile "$profile")
	[ -z "$storage" ] || launch+=(--storage "$storage")
	# Without a terminal, launch reads instance config from stdin.
	inc launch -q "$RIG_IMAGE" "$(target "$name")" "${launch[@]}" </dev/null
	inc config device add "$(target "$name")" tun unix-char source=/dev/net/tun path=/dev/net/tun >/dev/null
	if [ "$wan" = uplink ]; then
		[ -n "$network" ] || network=$(inc profile device get "${REMOTE:+$REMOTE:}${profile:-default}" eth0 network)
		[ -n "$network" ] || die "no network for the router's WAN; pass --network"
		inc config device add "$(target "$name")" wan nic network="$network" name=wan0 >/dev/null
	fi

	echo "==> installing rig packages"
	# shellcheck disable=SC2016
	in_rig "$name" sh -c 'for i in $(seq 60); do getent hosts deb.debian.org >/dev/null && exit 0; sleep 1; done; exit 1' ||
		die "rig has no network"
	in_rig "$name" sh -c "echo 'deb http://deb.debian.org/debian trixie-backports main' >/etc/apt/sources.list.d/backports.list"
	in_rig "$name" sh -c "export DEBIAN_FRONTEND=noninteractive; apt-get update -qq && apt-get install -y -qq --no-install-recommends -t trixie-backports qemu-system-riscv >/dev/null && apt-get install -y -qq --no-install-recommends $RIG_PACKAGES >/dev/null"
	local lib=/usr/local/lib/startwrt-rig upload="$RIG_DIR/incoming.img"
	case $image in *.gz) upload+=.gz ;; esac
	in_rig "$name" install -d -m 0700 "$RIG_DIR" /root/.ssh
	in_rig "$name" mkdir -p "$lib/virt"
	inc file push -q --uid 0 --gid 0 --mode 0755 "$HERE/rig.sh" "$(target "$name")$lib/virt/rig.sh"
	inc file push -q --uid 0 --gid 0 --mode 0644 "$HERE/gpt.mjs" "$(target "$name")$lib/virt/gpt.mjs"
	inc file push -q --uid 0 --gid 0 --mode 0755 "$HERE/../mgmt-install.sh" "$(target "$name")$lib/mgmt-install.sh"
	in_rig "$name" ln -sf "$lib/virt/rig.sh" /usr/local/bin/startwrt-rig
	inc file push -q --uid 0 --gid 0 --mode 0600 "$keys_file" "$(target "$name")/root/.ssh/authorized_keys"
	inc file push -q --uid 0 --gid 0 --mode 0600 "$image" "$(target "$name")$upload"
	in_rig "$name" systemctl enable --now ssh >/dev/null 2>&1 || in_rig "$name" systemctl enable --now sshd >/dev/null

	echo "==> installing the image and provisioning the router (minutes under emulation)"
	in_rig "$name" startwrt-rig install "$upload"
	in_rig "$name" rm -f "$upload"
	local start_args=(--wan sim)
	[ "$wan" = sim ] || start_args=(--wan uplink:wan0)
	in_rig "$name" startwrt-rig start "${start_args[@]}"
	in_rig "$name" startwrt-rig provision --password-file - --authorized-keys /root/.ssh/authorized_keys --mgmt-port "$MGMT_PORT" <"$password_file"
	in_rig "$name" startwrt-rig stop
	in_rig "$name" startwrt-rig snapshot save baseline
	in_rig "$name" startwrt-rig enable

	local rig_ip wan_ip
	rig_ip=$(in_rig "$name" sh -c "ip -4 -o addr show dev eth0 | awk '{print \$4}' | cut -d/ -f1 | head -1")
	wan_ip=$(in_rig "$name" startwrt-rig wait-management)
	cat <<EOF

==> management SSH is ready. Add to ~/.ssh/config:

Host wrt-rig
  HostName $rig_ip
  User root

Host wrt-bench
  HostName $wan_ip
  Port $MGMT_PORT
  User root
  ProxyJump wrt-rig
  HostKeyAlias startwrt-router-$name

Set IdentityFile on both aliases unless ssh-agent offers the key for --authorized-keys.
Verify both host keys on the first SSH connection before running preflight in batch mode.
Then: export WRT_RIG=wrt-rig MGMT_PORT=$MGMT_PORT; bench.sh preflight
Reset the router to the baseline: ssh wrt-rig 'systemctl stop startwrt-rig && startwrt-rig snapshot restore baseline && systemctl start startwrt-rig'
EOF
}

cmd_delete() {
	parse_common "$@"
	inc delete --force "$(target "${REST[0]:?name required}")"
}

cmd_exec() {
	parse_common "$@"
	set -- "${REST[@]}"
	local name=${1:?name required}
	shift
	[ "${1:-}" = -- ] && shift
	in_rig "$name" "$@"
}

main() {
	local cmd=${1:-}
	shift || true
	case $cmd in
	create) cmd_create "$@" ;;
	delete) cmd_delete "$@" ;;
	exec) cmd_exec "$@" ;;
	-h | --help | help | "") usage ;;
	*)
		usage >&2
		exit 2
		;;
	esac
}

main "$@"
