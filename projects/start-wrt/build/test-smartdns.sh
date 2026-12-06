#!/usr/bin/env bash
set -euo pipefail

source "$(dirname "$0")/smartdns.init"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
CONF="$work/smartdns.conf"
export work PATH="$work:$PATH"

procd_open_instance() { :; }
procd_close_instance() { :; }
procd_set_param() {
    if [[ $1 == command ]]; then
        command=("${@:2}")
    fi
}

cat > "$work/stub" <<'EOF'
#!/bin/sh
case "${0##*/}" in
    ip)
        [ "$*" = '-4 addr show dev lo up' ] || exit 2
        if [ "$(wc -l < "$work/trace")" -ge "$ready_after" ]; then
            echo '    inet 127.0.0.1/8 scope host lo'
        else
            echo '    inet 127.0.0.2/8 scope host lo'
        fi
        ;;
    sleep) echo "sleep $*" >> "$work/trace" ;;
    logger) echo warn >> "$work/trace" ;;
    smartdns) printf 'start %s\n' "$*" >> "$work/trace" ;;
esac
EOF
chmod +x "$work/stub"
for stub in ip sleep logger smartdns; do
    ln -s stub "$work/$stub"
done

command=()
start_service
[[ ${#command[@]} == 0 ]]

touch "$CONF"
start_service
for i in "${!command[@]}"; do
    if [[ ${command[i]} == /usr/sbin/smartdns ]]; then
        command[i]="$work/smartdns"
    fi
done

check_start() {
    local ready_after=$1 expected=$2
    : > "$work/trace"
    ready_after=$ready_after "${command[@]}"
    diff -u <(printf '%sstart -f -c %s\n' "$expected" "$CONF") "$work/trace"
}

check_start 0 ''
check_start 2 $'sleep 1\nsleep 1\n'
check_start 10 "$(printf 'sleep 1\n%.0s' {1..10})"$'\n'
check_start 11 "$(printf 'sleep 1\n%.0s' {1..10})"$'\nwarn\n'
printf '%s\n' 'SmartDNS startup tests passed'
