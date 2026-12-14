#!/bin/sh
# Runs on the router over SSH: opens the bench's management SSH port to the connecting WAN host alone.
# Usage: ssh <router> sh -s <port> <mgmt-install.sh

set -e
port=${1:?port required}
me=${SSH_CLIENT%% *}
[ -n "$me" ] || {
	echo "mgmt-install: run over SSH" >&2
	exit 1
}

uci -q delete dropbear.bench || true
uci set dropbear.bench=dropbear
uci set dropbear.bench.enable=1
uci set dropbear.bench.Port="$port"
uci set dropbear.bench.PasswordAuth=off
uci set dropbear.bench.RootPasswordAuth=off
uci commit dropbear
uci -q delete firewall.bench_mgmt || true
uci set firewall.bench_mgmt=rule
uci set firewall.bench_mgmt.name=bench_mgmt_ssh
uci set firewall.bench_mgmt.src=wan
uci set firewall.bench_mgmt.family=ipv4
uci set firewall.bench_mgmt.src_ip="$me"
uci set firewall.bench_mgmt.proto=tcp
uci set firewall.bench_mgmt.dest_port="$port"
uci set firewall.bench_mgmt.target=ACCEPT
uci commit firewall
/etc/init.d/dropbear reload
/etc/init.d/firewall reload >/dev/null 2>&1
echo "$me"
