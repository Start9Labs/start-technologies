set -uo pipefail
mount --make-rprivate /
mount -t tmpfs tmpfs /run
for ns in lan tun ctr; do
    ip netns add "$ns"
    ip netns exec "$ns" ip link set lo up
done
trap 'for ns in lan tun ctr; do ip netns pids "$ns" | xargs -r kill; done; kill $(jobs -p) 2>/dev/null; wait 2>/dev/null' EXIT
ip link set lo up
sysctl -qw net.ipv4.ip_forward=1 net.ipv6.conf.all.forwarding=1

ip link add eth0 type veth peer name l0
ip link set l0 netns lan
ip addr add 192.168.1.2/24 dev eth0
ip -6 addr add fd10::2/64 dev eth0 nodad
ip link set eth0 up
ip netns exec lan ip addr add 192.168.1.7/24 dev l0
ip netns exec lan ip -6 addr add fd10::7/64 dev l0 nodad
ip netns exec lan ip link set l0 up
for net in 172.16.0.0/16 10.9.0.0/24 192.168.2.0/24; do
    ip netns exec lan ip route add "$net" via 192.168.1.2
done
for net in fd00:3::/64 fd09::/64; do
    ip netns exec lan ip -6 route add "$net" via fd10::2
done

ip link add eth1 type dummy
ip addr add 192.168.2.2/24 dev eth1
ip link set eth1 up

ip link add wg0 type veth peer name t0
ip link set t0 netns tun
ip addr add 10.9.0.2/24 dev wg0
ip -6 addr add fd09::2/64 dev wg0 nodad
ip link set wg0 up
ip netns exec tun ip addr add 10.9.0.1/24 dev t0
ip netns exec tun ip -6 addr add fd09::1/64 dev t0 nodad
ip netns exec tun ip link set t0 up
ip netns exec tun ip route add default via 10.9.0.2
ip netns exec tun ip -6 route add default via fd09::2

# The container network as StartOS builds it: a port-less bridge holding the
# server's addresses, and a routed veth per container (LXC router mode).
ip link add "$BRIDGE" type bridge
ip addr add 172.16.0.1/16 dev "$BRIDGE"
ip addr add 172.16.0.2/16 dev "$BRIDGE"
ip -6 addr add fd00:3::1/64 dev "$BRIDGE" nodad
ip -6 addr add fd00:3::2/64 dev "$BRIDGE" nodad
ip link set "$BRIDGE" up
ip link add "$VETH" type veth peer name c0
ip link set c0 netns ctr
ip link set "$VETH" up
sysctl -qw "net.ipv4.conf.$VETH.proxy_arp=1" "net.ipv6.conf.$VETH.proxy_ndp=1"
ip -6 neigh add proxy fd00:3::1 dev "$VETH"
ip route add 172.16.0.3/32 dev "$VETH"
ip -6 route add fd00:3::3/128 dev "$VETH"
ip netns exec ctr ip addr add 172.16.0.3/32 dev c0
ip netns exec ctr ip -6 addr add fd00:3::3/128 dev c0 nodad
ip netns exec ctr ip link set c0 up
ip netns exec ctr ip route add 172.16.0.1 dev c0
ip netns exec ctr ip route add default via 172.16.0.1 dev c0
ip netns exec ctr ip -6 route add fd00:3::1 dev c0
ip netns exec ctr ip -6 route add default via fd00:3::1 dev c0

socat TCP6-LISTEN:8000,ipv6only=0,reuseaddr,fork SYSTEM:'echo host' &
ip netns exec ctr socat TCP6-LISTEN:9000,ipv6only=0,reuseaddr,fork SYSTEM:'echo ctr' &
ip netns exec lan socat TCP6-LISTEN:9100,ipv6only=0,reuseaddr,fork SYSTEM:'echo lan' &

# Forwards in the shape forward-port installs: DNAT plus a destination-only accept.
nft -f - <<EOF || exit 1
add table ip forwards
add chain ip forwards prerouting { type nat hook prerouting priority dstnat; }
add chain ip forwards postrouting { type nat hook postrouting priority srcnat; }
add rule ip forwards prerouting ip daddr 172.16.0.1 tcp dport 7000 dnat to 172.16.0.3:9000
add rule ip forwards prerouting ip daddr 10.9.0.2 tcp dport 7001 dnat to 172.16.0.3:9000
add rule ip forwards prerouting ip daddr 192.168.1.2 tcp dport 7002 dnat to 172.16.0.3:9000
add rule ip forwards postrouting ip saddr 172.16.0.0/16 oifname != { "$BRIDGE", "$VETH" } masquerade
EOF
nft "$ISOLATION" || exit 1
for attempt in {1..100}; do
    [ "$(ss -H -lnt 'sport = :8000' | wc -l)" -ge 1 ] &&
        [ "$(ip netns exec ctr ss -H -lnt 'sport = :9000' | wc -l)" -ge 1 ] &&
        [ "$(ip netns exec lan ss -H -lnt 'sport = :9100' | wc -l)" -ge 1 ] && break
    sleep 0.01
done

fail=0
expect() {
    local want=$1 from=$2 addr=$3 port=$4 got res
    if [ "$from" = host ]; then
        got=$(timeout 2 socat -T1 - "TCP:$addr:$port" < /dev/null 2> /dev/null)
    else
        got=$(ip netns exec "$from" timeout 2 socat -T1 - "TCP:$addr:$port" < /dev/null 2> /dev/null)
    fi
    res=blocked
    [ -n "$got" ] && res=reached
    if [ "$res" != "$want" ]; then
        echo "FAIL: $from -> $addr:$port $res, expected $want"
        fail=1
    fi
}

# Before any LAN address is known, every cross-interface delivery is dropped.
expect blocked lan 192.168.2.2 8000
expect blocked lan 10.9.0.2 8000
expect reached lan 192.168.1.2 8000

nft "$LAN_SET" || exit 1

expect blocked lan 172.16.0.1 8000
expect blocked lan '[fd00:3::1]' 8000
expect blocked lan 172.16.0.2 8000
expect blocked lan '[fd00:3::2]' 8000
expect blocked lan 10.9.0.2 8000
expect blocked lan '[fd09::2]' 8000
expect blocked lan 172.16.0.3 9000
expect blocked lan '[fd00:3::3]' 9000
expect blocked lan 172.16.0.1 7000
expect blocked lan 10.9.0.2 7001
expect reached lan 192.168.1.2 8000
expect reached lan '[fd10::2]' 8000
expect reached lan 192.168.1.2 7002
expect reached lan 192.168.2.2 8000

expect reached tun 10.9.0.2 8000
expect reached tun '[fd09::2]' 8000
expect reached tun 10.9.0.2 7001
expect reached tun 192.168.2.2 8000
expect blocked tun 172.16.0.1 8000
expect blocked tun 172.16.0.3 9000

expect reached ctr 172.16.0.1 8000
expect reached ctr '[fd00:3::1]' 8000
expect reached ctr 172.16.0.2 8000
expect reached ctr '[fd00:3::2]' 8000
expect reached ctr 10.9.0.2 8000
expect reached ctr 192.168.1.7 9100

expect reached host 172.16.0.1 8000
expect reached host 10.9.0.2 8000
expect reached host 172.16.0.3 9000

# Reloading the table keeps the LAN addresses.
nft "$ISOLATION" || exit 1
expect reached lan 192.168.2.2 8000
expect blocked lan 10.9.0.2 8000

exit $fail
