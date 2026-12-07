#!/usr/bin/env bash

set -euo pipefail

WRT_HOST=${WRT_HOST:-wrt-bench}
OS_HOST=${OS_HOST:-os-bench}
WRT_CONSOLE=${WRT_CONSOLE:-/dev/wrt-console}
WRT_CONSOLE_BAUD=${WRT_CONSOLE_BAUD:-115200}
WRT_RIG=${WRT_RIG:-}
RIG_CMD=${RIG_CMD:-startwrt-rig}
MGMT_PORT=${MGMT_PORT:-2222}
BENCH_STATE_DIR=${BENCH_STATE_DIR:-${XDG_STATE_HOME:-$HOME/.local/state}/startwrt-bench}
BENCH_PASSWORD_FILE=${BENCH_PASSWORD_FILE:-${XDG_CONFIG_HOME:-$HOME/.config}/startwrt-bench/root-password}
UI_TUNNEL_SESSION=wrt-ui-tunnel
CONSOLE_SESSION=wrt-console
CONSOLE_LOG=$BENCH_STATE_DIR/console.log
SNAPSHOT_DIR=$BENCH_STATE_DIR/snapshots

REPO_ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)
source "$REPO_ROOT/build/rust-build-profile.sh"

usage() {
	cat <<'EOF'
Usage: bench.sh <command> [args]

  mgmt install|status|remove        the bench's own SSH port on the router, independent of Remote Access
  preflight [--with-os]             check the bench hosts, the console, and router capabilities;
                                    os-bench fails the check only with --with-os
  deployed                          compare the local startwrt build with the router's binary
  smoke                             run the standing regression checks (LAN client, UI both sides, log)
  wait-ssh [timeout]                wait until the router answers SSH (default 180s)

  console start|stop|status         run a background reader that logs the serial console
  console login                     log in as root at the console's login prompt
  console run <cmd> [timeout]       run a shell command on the console, print its output, exit with its status
  console send <line>               write one line to the console without waiting
  console log [lines]               print the tail of the console log (default 100)
  console wait <regex> [timeout]    wait for new console output matching a regex (default 180s)

  ui rpc <method> [params-json]     call an RPC method through the daemon's login, as the web UI does
  ui login                          revoke the UI key and enroll a fresh one
  ui tunnel [port]|stop             forward a local port to the router UI for a browser (default 8443)

  snapshot save [label]             copy a sysupgrade config backup of the router to local state
  snapshot restore <label>          restore a saved backup onto the router and reboot it
  snapshot list

  lan-client vlans                  list the VLANs on br-lan and the interface each one serves
  lan-client up <name> [--vid N] [--mac M] [--hostname H] [--dhcp-opts "O1 O2"]
                                    attach a synthetic LAN client to br-lan and lease an address
  lan-client exec <name> <cmd...>   run a command inside a synthetic client
  lan-client down <name>|--all
  lan-client list

With WRT_RIG set to the SSH alias of a virtual bench's rig (virt/README.md), the console
commands use the rig's console log and input instead of WRT_CONSOLE.

Environment: WRT_HOST, OS_HOST, WRT_CONSOLE, WRT_CONSOLE_BAUD, WRT_RIG, RIG_CMD, MGMT_PORT,
             BENCH_STATE_DIR, BENCH_PASSWORD_FILE, PROFILE
EOF
}

die() {
	echo "bench: $*" >&2
	exit 1
}

wrt() { ssh -o BatchMode=yes -o ConnectTimeout=5 "$WRT_HOST" "$@"; }
wrt22() { ssh -p 22 -o BatchMode=yes -o ConnectTimeout=5 "$WRT_HOST" "$@"; }
os() { ssh -o BatchMode=yes -o ConnectTimeout=10 "$OS_HOST" "$@"; }
rig() { wan_side "$RIG_CMD" "$@"; }
# Runs a command on the router's WAN side: the rig of a virtual bench, else this machine.
wan_side() {
	if [ -n "$WRT_RIG" ]; then
		ssh -o BatchMode=yes -o ConnectTimeout=5 "$WRT_RIG" "$(printf '%q ' "$@")"
	else
		"$@"
	fi
}

state_dir() {
	mkdir -p "$SNAPSHOT_DIR"
	chmod 700 "$BENCH_STATE_DIR" "$SNAPSHOT_DIR"
}

ok() { printf '  ok    %s\n' "$*"; }
bad() {
	printf '  FAIL  %s\n' "$*"
	PREFLIGHT_FAILED=1
}
note() { printf '  --    %s\n' "$*"; }

ssh_option() { ssh -G "$1" 2>/dev/null | awk -v k="$2" '$1 == k { print $2 }'; }

ssh_alias_configured() { [ "$(ssh_option "$1" hostname)" != "$1" ]; }

cmd_preflight() {
	local need_os=0
	case ${1:-} in
	--with-os) need_os=1 ;;
	"") ;;
	*) die "unknown preflight option: $1" ;;
	esac
	local os_bad=bad alias_bad
	[ "$need_os" = 1 ] || os_bad=note
	PREFLIGHT_FAILED=0
	echo "local"
	local tools="ssh awk node"
	[ -n "$WRT_RIG" ] || tools+=" tmux stty"
	for tool in $tools; do
		command -v "$tool" >/dev/null && ok "$tool" || bad "$tool not installed"
	done
	for host in "$WRT_HOST" "$OS_HOST"; do
		alias_bad=bad
		[ "$host" != "$OS_HOST" ] || alias_bad=$os_bad
		ssh_alias_configured "$host" && ok "ssh alias $host" || $alias_bad "ssh alias $host has no HostName in ~/.ssh/config"
	done

	if [ "$(ssh_option "$WRT_HOST" port)" = "$MGMT_PORT" ]; then
		ok "$WRT_HOST on management port $MGMT_PORT"
	else
		bad "$WRT_HOST is not on management port $MGMT_PORT (bench.sh mgmt install)"
	fi

	echo "router ($WRT_HOST)"
	if wrt true 2>/dev/null; then
		ok "ssh"
		if ! wrt 'sh -s' <<'EOF' | sed 's/^/  /'; then
. /etc/openwrt_release 2>/dev/null
printf 'ok    board %s, %s\n' "$(cat /tmp/sysinfo/board_name 2>/dev/null)" "$DISTRIB_DESCRIPTION"
printf 'ok    startwrt sha256 %s\n' "$(sha256sum /usr/bin/startwrt | cut -c1-16)"
printf 'ok    uptime %s\n' "$(uptime | sed 's/^ *//')"
if ip link add bench-probe0 type veth peer name bench-probe1 2>/dev/null; then
	ip link del bench-probe0
	echo 'ok    veth (lan-client available)'
else
	echo 'FAIL  no veth support (kmod-veth): lan-client unavailable'
	exit 1
fi
for t in udhcpc nslookup nc curl tcpdump; do
	if command -v $t >/dev/null; then echo "ok    $t"; else echo "--    $t not installed"; fi
done
EOF
			bad "router capability check failed"
		fi
	else
		bad "ssh $WRT_HOST unreachable (is Remote Access on? recover over the console)"
	fi

	echo "LAN client ($OS_HOST)"
	if os true 2>/dev/null; then
		ok "ssh (via $(ssh_option "$OS_HOST" proxyjump))"
		note "default route: $(os 'ip route show default' | head -1)"
		if os 'sudo -n start-cli git-info' >/dev/null 2>&1; then
			ok "sudo start-cli"
		else
			$os_bad "sudo start-cli failed on $OS_HOST"
		fi
	else
		$os_bad "ssh $OS_HOST unreachable"
	fi

	if [ -n "$WRT_RIG" ]; then
		echo "console (rig $WRT_RIG)"
		local status err
		err=$(mktemp)
		# An SSH ProxyCommand may warn on stderr; only stdout is the rig's status.
		if status=$(rig status 2>"$err"); then
			status=${status//$'\n'/, }
			grep -q '^running' <<<"$status" && ok "$status" || bad "router $status (startwrt-rig start)"
		else
			bad "rig unreachable: $(tail -n 1 "$err")"
		fi
		rm -f "$err"
	else
		echo "console ($WRT_CONSOLE)"
		if [ -r "$WRT_CONSOLE" ] && [ -w "$WRT_CONSOLE" ]; then
			ok "device read/write"
		elif [ -e "$WRT_CONSOLE" ]; then
			bad "no read/write access to $WRT_CONSOLE (see the udev rule in AGENTS.md)"
		else
			bad "$WRT_CONSOLE missing (adapter unplugged, or udev rule not installed)"
		fi
		console_running && ok "reader running, log $CONSOLE_LOG" || note "reader stopped (bench.sh console start)"
	fi

	echo "router password ($BENCH_PASSWORD_FILE)"
	if (router_password >/dev/null) 2>/dev/null; then
		ok "present, mode 600"
		if ui_rpc wan.ipv4-get 2>/dev/null | grep -q '"result"'; then
			ok "UI session through the daemon's login"
		else
			bad "UI login failed (wrong password in $BENCH_PASSWORD_FILE?)"
		fi
	else
		bad "missing or not mode 600: UI and console login unavailable"
	fi

	[ "$PREFLIGHT_FAILED" = 0 ] || exit 1
}

cmd_deployed() {
	set_build_profile
	local bin=$REPO_ROOT/target/riscv64gc-unknown-linux-musl/$PROFILE/startwrt
	[ -f "$bin" ] || die "no local build at $bin"
	local here there
	here=$(sha256sum "$bin" | cut -d' ' -f1)
	there=$(wrt 'sha256sum /usr/bin/startwrt' | cut -d' ' -f1)
	if [ "$here" = "$there" ]; then
		echo "deployed: router runs $bin ($(cut -c1-16 <<<"$here"))"
	else
		echo "NOT deployed: local $(cut -c1-16 <<<"$here"), router $(cut -c1-16 <<<"$there")"
		exit 1
	fi
}

cmd_wait_ssh() {
	local timeout=${1:-180} start=$SECONDS
	until wrt true 2>/dev/null; do
		((SECONDS - start < timeout)) || die "router SSH not back after ${timeout}s"
		sleep 3
	done
	echo "router SSH up after $((SECONDS - start))s"
}

# A rig logs its console from boot; no local reader runs.
console_running() { [ -n "$WRT_RIG" ] || tmux has-session -t "$CONSOLE_SESSION" 2>/dev/null; }

console_size() {
	if [ -n "$WRT_RIG" ]; then rig console size; else stat -c %s "$CONSOLE_LOG" 2>/dev/null || echo 0; fi
}

console_since() {
	if [ -n "$WRT_RIG" ]; then rig console since "$1"; else tail -c +"$(($1 + 1))" "$CONSOLE_LOG"; fi | tr -d '\r'
}

console_expect() {
	local from=$1 regex=$2 timeout=$3 out start=$SECONDS
	until out=$(console_since "$from") && grep -Eq -- "$regex" <<<"$out"; do
		((SECONDS - start < timeout)) || {
			echo "$out"
			return 1
		}
		sleep 0.5
	done
	echo "$out"
}

console_write() {
	if [ -n "$WRT_RIG" ]; then
		printf '%s\n' "$1" | rig console type
		return
	fi
	console_running || die "console reader not running (bench.sh console start)"
	[ -w "$WRT_CONSOLE" ] || die "no write access to $WRT_CONSOLE"
	printf '%s\r' "$1" >"$WRT_CONSOLE"
}

router_password() {
	[ -r "$BENCH_PASSWORD_FILE" ] || die "no router password at $BENCH_PASSWORD_FILE (see AGENTS.md)"
	[ "$(stat -c %a "$BENCH_PASSWORD_FILE")" = 600 ] || die "$BENCH_PASSWORD_FILE must be mode 600"
	head -n 1 "$BENCH_PASSWORD_FILE"
}

cmd_console() {
	local sub=${1:-status}
	shift || true
	if [ -n "$WRT_RIG" ]; then
		case $sub in
		start | stop | status)
			echo "the rig $WRT_RIG logs the console; nothing to $sub"
			return
			;;
		log)
			rig console log "${1:-100}"
			return
			;;
		esac
	fi
	case $sub in
	start)
		console_running && {
			echo "console reader already running"
			return
		}
		[ -r "$WRT_CONSOLE" ] && [ -w "$WRT_CONSOLE" ] || die "no read/write access to $WRT_CONSOLE"
		state_dir
		tmux new-session -d -s "$CONSOLE_SESSION" \
			"stty -F '$WRT_CONSOLE' $WRT_CONSOLE_BAUD raw -echo -crtscts -ixon -hupcl && exec cat '$WRT_CONSOLE' >>'$CONSOLE_LOG'"
		sleep 0.5
		console_running || die "console reader exited at once; check $WRT_CONSOLE"
		echo "console reader started, log $CONSOLE_LOG"
		;;
	stop)
		tmux kill-session -t "$CONSOLE_SESSION" 2>/dev/null && echo "console reader stopped" || echo "console reader not running"
		;;
	status)
		console_running && echo "running, log $CONSOLE_LOG" || echo "stopped"
		;;
	log)
		tail -n "${1:-100}" "$CONSOLE_LOG" | tr -d '\r'
		;;
	wait)
		local regex=${1:?regex required} timeout=${2:-180}
		console_running || die "console reader not running"
		console_expect "$(console_size)" "$regex" "$timeout" ||
			die "no console output matching /$regex/ within ${timeout}s"
		;;
	send)
		console_write "$*"
		;;
	login)
		local from out
		from=$(console_size)
		console_write ""
		out=$(console_expect "$from" 'login: *$|# *$' 15) || die "console shows neither a login prompt nor a shell"
		if grep -Eq 'login: *$' <<<"$out"; then
			from=$(console_size)
			console_write root
			console_expect "$from" 'Password: *$' 15 >/dev/null || die "console asked for no password"
			from=$(console_size)
			console_write "$(router_password)"
			console_expect "$from" '# *$' 20 >/dev/null || die "console login failed"
		fi
		echo "console logged in"
		;;
	run)
		local cmd=${1:?command required} timeout=${2:-60} tag from out status
		tag=$RANDOM$RANDOM
		from=$(console_size)
		console_write "$cmd; echo __BENCH_\"$tag\"__\$?"
		out=$(console_expect "$from" "__BENCH_${tag}__[0-9]+" "$timeout") || {
			echo "$out"
			die "console command did not finish within ${timeout}s (bench.sh console login first)"
		}
		status=$(grep -Eo "__BENCH_${tag}__[0-9]+" <<<"$out" | tail -1 | sed 's/.*__//')
		sed -e '0,/__\$?$/d' -e '${/# *$/d}' -e "/__BENCH_${tag}__/d" <<<"$out"
		return "$status"
		;;
	*) die "unknown console command: $sub" ;;
	esac
}

cmd_snapshot() {
	local sub=${1:-list}
	shift || true
	state_dir
	case $sub in
	save)
		local label=${1:-$(date +%Y%m%d-%H%M%S)} file
		file=$SNAPSHOT_DIR/$label.tar.gz
		[ -e "$file" ] && die "snapshot $label exists"
		wrt 'umask 077; sysupgrade -b /tmp/bench-snapshot.tar.gz >/dev/null 2>&1'
		(
			umask 077
			wrt 'cat /tmp/bench-snapshot.tar.gz; rm -f /tmp/bench-snapshot.tar.gz' >"$file"
		)
		tar -tzf "$file" >/dev/null || {
			rm -f "$file"
			die "snapshot is not a valid archive"
		}
		echo "saved $label ($(tar -tzf "$file" | wc -l) files)"
		;;
	restore)
		local label=${1:?label required} file
		file=$SNAPSHOT_DIR/$label.tar.gz
		[ -f "$file" ] || die "no snapshot $label"
		wrt 'umask 077; cat >/tmp/bench-restore.tar.gz' <"$file"
		wrt 'sysupgrade -r /tmp/bench-restore.tar.gz && rm -f /tmp/bench-restore.tar.gz && { (sleep 1; reboot) </dev/null >/dev/null 2>&1 & }'
		echo "restored $label; router rebooting"
		sleep 10
		cmd_wait_ssh 240
		;;
	list)
		ls -1t "$SNAPSHOT_DIR" 2>/dev/null | sed 's/\.tar\.gz$//'
		;;
	*) die "unknown snapshot command: $sub" ;;
	esac
}

LAN_CLIENT_REMOTE=$(
	cat <<'EOF'
set -e
BR=br-lan
DIR=/tmp/bench
filtering() { [ "$(cat /sys/class/net/$BR/bridge/vlan_filtering 2>/dev/null)" = 1 ]; }
mac_for() { echo "$1" | md5sum | sed 's/^\(..\)\(..\)\(..\)\(..\).*/02:b0:\1:\2:\3:\4/'; }
dhcp_script() {
	mkdir -p "$DIR"
	cat >"$DIR/udhcpc.sh" <<'SCRIPT'
#!/bin/sh
case "$1" in
deconfig) ip -4 addr flush dev "$interface" ;;
bound|renew)
	ip -4 addr flush dev "$interface"
	ip addr add "$ip/${mask:-24}" dev "$interface"
	[ -n "$router" ] && ip route replace default via "${router%% *}" dev "$interface"
	: >"$RESOLV"
	for d in $dns; do echo "nameserver $d" >>"$RESOLV"; done
	;;
esac
SCRIPT
	chmod +x "$DIR/udhcpc.sh"
}
sub=$1; shift
case $sub in
vlans)
	if filtering; then
		echo "vlan_filtering on; VIDs by interface:"
		for dev in /sys/class/net/$BR.*; do
			[ -e "$dev" ] || continue
			vid=${dev##*.}
			iface=$(uci show network | grep "\.device='$BR.$vid'" | head -1 | cut -d. -f2)
			printf '  vid %-5s %s %s\n' "$vid" "${iface:-?}" "$(ip -4 -br addr show dev $BR.$vid | awk '{print $3}')"
		done
	else
		echo "vlan_filtering off: one untagged LAN ($(ip -4 -br addr show dev $BR | awk '{print $3}'))"
	fi
	;;
up)
	name=$1; shift
	vid=; mac=; host=$name; opts=
	while [ $# -gt 0 ]; do
		case $1 in
		--vid) vid=$2; shift 2 ;;
		--mac) mac=$2; shift 2 ;;
		--hostname) host=$2; shift 2 ;;
		--dhcp-opts) opts=$2; shift 2 ;;
		*) echo "unknown option $1" >&2; exit 2 ;;
		esac
	done
	ns=bench-$name; veth=bv-$name
	[ ${#veth} -le 15 ] || { echo "name too long (max 12 chars)" >&2; exit 2; }
	[ -n "$mac" ] || mac=$(mac_for "$name")
	if ! ip netns list | grep -qw "$ns"; then
		ip netns add "$ns"
		ip link add "$veth" type veth peer name bp-$name
		ip link set bp-$name netns "$ns"
		ip -n "$ns" link set bp-$name name eth0
		ip -n "$ns" link set eth0 address "$mac"
		ip -n "$ns" link set lo up
	fi
	ip link set "$veth" master $BR up
	if filtering; then
		[ -n "$vid" ] || { echo "vlan_filtering is on: pass --vid (see lan-client vlans)" >&2; exit 2; }
		bridge vlan del dev "$veth" vid 1 2>/dev/null || true
		bridge vlan add dev "$veth" vid "$vid" pvid untagged
	elif [ -n "$vid" ] && [ "$vid" != 1 ]; then
		echo "vlan_filtering is off: --vid $vid has no effect" >&2; exit 2
	fi
	ip -n "$ns" link set eth0 up
	dhcp_script
	mkdir -p /etc/netns/$ns
	optargs=
	for o in $opts; do optargs="$optargs -O $o"; done
	ip netns exec "$ns" env RESOLV=/etc/netns/$ns/resolv.conf \
		udhcpc -i eth0 -n -q -t 5 -T 2 -s "$DIR/udhcpc.sh" -x hostname:"$host" $optargs >/dev/null
	echo "$name: mac $mac vid ${vid:-untagged}"
	ip -n "$ns" -br addr show dev eth0
	ip -n "$ns" route show default
	;;
exec)
	name=$1; shift
	ip netns exec "bench-$name" "$@"
	;;
down)
	if [ "$1" = --all ]; then
		names=$(ip netns list | awk '{print $1}' | sed -n 's/^bench-//p')
	else
		names=$1
	fi
	for n in $names; do
		ip link del "bv-$n" 2>/dev/null || true
		ip netns del "bench-$n" 2>/dev/null || true
		rm -rf "/etc/netns/bench-$n"
		echo "removed $n"
	done
	;;
list)
	for n in $(ip netns list | awk '{print $1}' | sed -n 's/^bench-//p'); do
		printf '%-12s %s %s\n' "$n" \
			"$(ip -n bench-$n -br link show dev eth0 | awk '{print $3}')" \
			"$(ip -n bench-$n -4 -br addr show dev eth0 | awk '{print $3}')"
	done
	;;
*) echo "unknown lan-client command: $sub" >&2; exit 2 ;;
esac
EOF
)

sq() { printf "'%s'" "${1//\'/\'\\\'\'}"; }

cmd_lan_client() {
	[ $# -ge 1 ] || die "lan-client needs a command"
	local args="" a
	for a in "$@"; do args+=" $(sq "$a")"; done
	wrt 'mkdir -p /tmp/bench && cat >/tmp/bench/lan-client.sh' <<<"$LAN_CLIENT_REMOTE"
	wrt "sh /tmp/bench/lan-client.sh$args"
}

is_rfc1918() {
	case $1 in
	10.* | 192.168.* | 172.1[6-9].* | 172.2[0-9].* | 172.3[01].*) return 0 ;;
	*) return 1 ;;
	esac
}

cmd_mgmt() {
	case ${1:-status} in
	install)
		local me
		me=$(wrt22 "sh -s $MGMT_PORT" <"$REPO_ROOT/projects/start-wrt/bench/mgmt-install.sh") ||
			die "install needs SSH on port 22, which Remote Access opens"
		sleep 2
		ssh -p "$MGMT_PORT" -o BatchMode=yes -o ConnectTimeout=5 "$WRT_HOST" true ||
			die "management port $MGMT_PORT does not answer"
		echo "management SSH on port $MGMT_PORT, admitted from $me only"
		[ "$(ssh_option "$WRT_HOST" port)" = "$MGMT_PORT" ] ||
			echo "set 'Port $MGMT_PORT' under 'Host $WRT_HOST' in ~/.ssh/config"
		;;
	status)
		wrt "uci -q show dropbear.bench; uci -q show firewall.bench_mgmt" || die "no management SSH"
		;;
	remove)
		wrt22 "uci -q delete dropbear.bench; uci -q delete firewall.bench_mgmt; uci commit dropbear; uci commit firewall; /etc/init.d/firewall reload >/dev/null 2>&1; /etc/init.d/dropbear reload" ||
			die "remove needs SSH on port 22, which Remote Access opens"
		echo "management SSH removed; point $WRT_HOST back at port 22"
		;;
	*) die "unknown mgmt command: $1" ;;
	esac
}

UI_KEY=$BENCH_STATE_DIR/ui-key.pem

UI_REMOTE=$(
	cat <<'EOF'
read -r ip
read -r login
read -r login_sig
read -r req
read -r req_sig
read -r retry_sig
call() {
	curl -sk -m 60 "https://$ip/rpc/v1" -H 'Content-Type: application/json' \
		-H "X-Start-Auth-Sig: $2" --data-binary "$1"
}
out=$(call "$req" "$req_sig")
case $out in *'"code":34'*)
	call "$login" "$login_sig" >/dev/null
	out=$(call "$req" "$retry_sig")
	;;
esac
echo "$out"
EOF
)

UI_SIGN=$(
	cat <<'EOF'
const crypto = require('node:crypto')
const fs = require('node:fs')
const [repoRoot, keyFile, ip, method, params] = process.argv.slice(1)
const { auth } = require(require('node:path').join(repoRoot, 'shared-libs/ts-modules/start-core/dist'))
const password = fs.readFileSync(0, 'utf8').replace(/\n$/, '')

let key
try {
	key = crypto.createPrivateKey(fs.readFileSync(keyFile))
} catch {
	key = crypto.generateKeyPairSync('ed25519').privateKey
	fs.writeFileSync(keyFile, key.export({ type: 'pkcs8', format: 'pem' }), { mode: 0o600 })
}
const pem = crypto.createPublicKey(key).export({ type: 'spki', format: 'pem' })

async function main() {
	const privateKey = await crypto.webcrypto.subtle.importKey(
		'pkcs8', key.export({ type: 'pkcs8', format: 'der' }), 'Ed25519', false, ['sign'],
	)
	const identity = { privateKey, pubkeyPem: pem }
	const login = JSON.stringify({ jsonrpc: '2.0', id: 0, method: 'auth.login', params: { password, pubkey: pem } })
	const req = JSON.stringify({ jsonrpc: '2.0', id: 1, method, params: JSON.parse(params) })
	const sign = body => auth.signRequest(identity, ip, Buffer.from(body))
	const [loginSig, reqSig, retrySig] = await Promise.all([sign(login), sign(req), sign(req)])
	console.log([ip, login, loginSig, req, reqSig, retrySig].join('\n'))
}
main()
EOF
)

ui_rpc() {
	local method=$1 params=${2:-'{}'} ip
	node -e 'JSON.parse(process.argv[1])' "$params" 2>/dev/null || die "params must be JSON"
	state_dir
	ip=$(wrt 'uci -q get network.lan.ipaddr')
	router_password | node -e "$UI_SIGN" "$REPO_ROOT" "$UI_KEY" "${ip%/*}" "$method" "$params" |
		wrt "sh -c $(sq "$UI_REMOTE")"
}

cmd_ui() {
	case ${1:-} in
	rpc)
		ui_rpc "${2:?method required}" "${3:-}"
		;;
	login)
		[ -f "$UI_KEY" ] && ui_rpc auth.logout >/dev/null 2>&1 || true
		rm -f "$UI_KEY"
		ui_rpc wan.ipv4-get | grep -q '"result"' && echo "UI session started" || die "UI login failed"
		;;
	tunnel)
		if [ "${2:-}" = stop ]; then
			tmux kill-session -t "$UI_TUNNEL_SESSION" 2>/dev/null && echo "UI tunnel stopped" || echo "UI tunnel not running"
			return
		fi
		local port=${2:-8443} lan
		lan=$(wrt 'uci -q get network.lan.ipaddr')
		tmux kill-session -t "$UI_TUNNEL_SESSION" 2>/dev/null || true
		tmux new-session -d -s "$UI_TUNNEL_SESSION" \
			"exec ssh -N -o BatchMode=yes -o ExitOnForwardFailure=yes -L 127.0.0.1:$port:${lan%/*}:443 $WRT_HOST"
		sleep 2
		tmux has-session -t "$UI_TUNNEL_SESSION" 2>/dev/null || die "UI tunnel failed to start"
		echo "router UI at https://127.0.0.1:$port/ (login password: $BENCH_PASSWORD_FILE)"
		;;
	*) die "ui needs rpc, login, or tunnel" ;;
	esac
}

cmd_smoke() {
	PREFLIGHT_FAILED=0
	local name=smoke gw wan
	echo "LAN (synthetic client)"
	cmd_lan_client down "$name" >/dev/null
	if cmd_lan_client up "$name" --vid 1 >/dev/null 2>&1; then
		ok "DHCP lease $(cmd_lan_client exec "$name" ip -4 -br addr show dev eth0 | awk '{print $3}')"
		gw=$(cmd_lan_client exec "$name" ip route show default | awk '{print $3; exit}')
		cmd_lan_client exec "$name" nslookup start9.com >/dev/null 2>&1 && ok "DNS" || bad "DNS lookup failed"
		[ "$(cmd_lan_client exec "$name" curl -s -o /dev/null -m 10 -w '%{http_code}' https://start9.com)" = 200 ] &&
			ok "HTTPS to the internet" || bad "HTTPS to the internet failed"
		[ "$(cmd_lan_client exec "$name" curl -sk -o /dev/null -m 10 -w '%{http_code}' "https://$gw/")" = 200 ] &&
			ok "router UI from LAN ($gw)" || bad "router UI from LAN ($gw) failed"
	else
		bad "synthetic client got no lease"
	fi
	cmd_lan_client down "$name" >/dev/null

	echo "WAN (${WRT_RIG:-this machine})"
	local mode expect ui ssh22
	wan=$(ssh_option "$WRT_HOST" hostname)
	mode=$(wrt 'uci -q get startwrt.preferences.remote_access' || echo never)
	case $mode in
	always) expect=open ;;
	behind-nat | default) is_rfc1918 "$wan" && expect=open || expect=closed ;;
	*) expect=closed ;;
	esac
	ui=$(wan_side curl -sk -o /dev/null -m 10 -w '%{http_code}' "https://$wan/" || true)
	wrt22 true 2>/dev/null && ssh22=open || ssh22=closed
	[ "$ui" = 200 ] && ui=open || ui=closed
	if [ "$ui" = "$expect" ] && [ "$ssh22" = "$expect" ]; then
		ok "Remote Access $mode: UI and SSH on port 22 $expect from WAN"
	else
		bad "Remote Access $mode: expected $expect from WAN, UI $ui, SSH on port 22 $ssh22"
	fi

	echo "router log"
	local errors
	errors=$(wrt "logread -e startwrt | grep -E ' ERROR |panicked'" || true)
	if [ -z "$errors" ]; then
		ok "no startwrt errors since boot"
	else
		bad "startwrt errors since boot:"
		sed 's/^/          /' <<<"$errors"
	fi

	echo "StartOS client ($OS_HOST)"
	if os true 2>/dev/null; then
		[ "$(os "curl -s -o /dev/null -m 10 -w '%{http_code}' https://start9.com")" = 200 ] &&
			ok "HTTPS to the internet" || bad "HTTPS to the internet failed"
	else
		note "unreachable; skipped"
	fi

	[ "$PREFLIGHT_FAILED" = 0 ] || exit 1
}

main() {
	local cmd=${1:-}
	shift || true
	case $cmd in
	preflight) cmd_preflight "$@" ;;
	deployed) cmd_deployed ;;
	mgmt) cmd_mgmt "$@" ;;
	ui) cmd_ui "$@" ;;
	smoke) cmd_smoke ;;
	wait-ssh) cmd_wait_ssh "$@" ;;
	console) cmd_console "$@" ;;
	snapshot) cmd_snapshot "$@" ;;
	lan-client) cmd_lan_client "$@" ;;
	-h | --help | help | "") usage ;;
	*)
		usage >&2
		exit 2
		;;
	esac
}

main "$@"
