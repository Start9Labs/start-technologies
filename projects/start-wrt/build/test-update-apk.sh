#!/usr/bin/env bash
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"

test_dir=$(mktemp -d)
trap 'rm -rf "$test_dir"' EXIT
mkdir "$test_dir/bin"
export PATH="$test_dir/bin:$PATH"
export DEPLOY_LOG="$test_dir/deploy"

cat >"$test_dir/bin/ssh" <<'SH'
#!/bin/sh
[ "$1" = 'root@fixture' ] || exit 1
shift
case "$*" in
	'cat /etc/apk/arch') echo "$ROUTER_ARCH" ;;
	'test -f /rom/lib/apk/packages/startwrt-image.list') [ "$PACKAGED_IMAGE" = 1 ] ;;
	'apk add '*) printf '%s\n' "$*" >>"$DEPLOY_LOG" ;;
	*) exit 1 ;;
esac
SH
cat >"$test_dir/bin/scp" <<'SH'
#!/bin/sh
printf '%s\n' "$2" >>"$DEPLOY_LOG"
SH
chmod +x "$test_dir/bin/ssh" "$test_dir/bin/scp"

mk=projects/start-wrt/build.mk
deploy() {
	local apk="$test_dir/startwrt-$ROUTER_ARCH.apk"
	touch "$apk"
	MAKEFLAGS= make -f "$mk" "MAKE=make -f $mk -o '$apk'" \
		"STARTWRT_APK_PREFIX=$test_dir/startwrt-" STARTWRT_REMOTE=root@fixture "$@" start-wrt-update-apk
}

export ROUTER_ARCH=riscv64_generic PACKAGED_IMAGE=1
deploy -n
[ ! -s "$DEPLOY_LOG" ]

if PACKAGED_IMAGE=0 deploy; then
	echo 'A K1 without startwrt-image accepted an apk deploy' >&2
	exit 1
fi
[ ! -s "$DEPLOY_LOG" ]

deploy
grep -Fxq "$test_dir/startwrt-riscv64_generic.apk" "$DEPLOY_LOG"
grep -Fq 'apk add --allow-untrusted --force-reinstall ' "$DEPLOY_LOG"

: >"$DEPLOY_LOG"
ROUTER_ARCH=aarch64_generic PACKAGED_IMAGE=0 deploy
grep -Fxq "$test_dir/startwrt-aarch64_generic.apk" "$DEPLOY_LOG"
