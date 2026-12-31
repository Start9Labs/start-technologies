#!/bin/bash
set -eo pipefail

# Usage: apk-feed.sh <private key> <feed dir> <package>...
#        Writes each package as <feed dir>/<arch>/<name>-<version>.apk, then signs
#        each of those architectures' packages.adb over every package in its directory.
#        <feed dir>/startwrt.pem is the key's public half, which a router installs in
#        /etc/apk/keys.
#        Callers pass one build's packages and a fresh feed dir: Settings refuses an update
#        while the router's feeds offer StartWRT more than once.

if [ "$#" -lt 3 ]; then
	echo "Usage: $0 <private key> <feed dir> <package>..." >&2
	exit 1
fi
key=$(realpath "$1")
feed=$(realpath -m "$2")
shift 2
packages=()
for package in "$@"; do packages+=("$(realpath "$package")"); done

ROOT="$(git rev-parse --show-toplevel)"
cd "$ROOT"
source projects/start-wrt/build/openwrt-sdk.sh
sdk_prepare

mkdir -p "$feed"
openssl pkey -in "$key" -pubout -out "$feed/startwrt.pem"

declare -A arches=()
for package in "${packages[@]}"; do
	name=$(sdk_apk_field "$package" name)
	version=$(sdk_apk_field "$package" version)
	arch=$(sdk_apk_field "$package" arch)
	if [ -z "$name" ] || [ -z "$version" ] || [ -z "$arch" ]; then
		echo "ERROR: $package has no name, version or architecture" >&2
		exit 1
	fi
	mkdir -p "$feed/$arch"
	cp "$package" "$feed/$arch/$name-$version.apk"
	arches[$arch]=1
done

for arch in "${!arches[@]}"; do
	sdk_apk mkndx --allow-untrusted --sign-key "$key" \
		--output "$feed/$arch/packages.adb" "$feed/$arch"/*.apk
	echo "==> $feed/$arch/packages.adb"
done
