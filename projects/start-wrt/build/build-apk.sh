#!/bin/bash
set -eo pipefail

# Usage: build-apk.sh --pin     writes the SDK pin to build/openwrt-sdk-version
#        STARTWRT_PREBUILT=<binary for those architectures> STARTWRT_VERSION=<version> \
#          STARTWRT_PKGARCHES="<OpenWrt package architectures>" OUT_PREFIX=<path prefix> build-apk.sh
#        Writes <OUT_PREFIX><architecture>.apk for each architecture.
#        A relative STARTWRT_PREBUILT is taken from the repo root.
#        STARTWRT_RELEASE and STARTWRT_FEED pass through to package/startwrt/Makefile.
#        A package with a feed trusts the P-521 signing subkey of STARTWRT_FEED_KEYRING,
#        taken from the repo root when relative.

ROOT="$(git rev-parse --show-toplevel)"
cd "$ROOT"
source projects/start-wrt/build/openwrt-sdk.sh

if [ "$1" = "--pin" ]; then
	echo "==> Resolving SDK for OpenWrt $OPENWRT_VERSION ($SDK_TARGET_PATH)..."
	sums=$(curl -fsSL "$SDK_RELEASE_BASE/sha256sums")
	line=$(echo "$sums" | grep -E ' \*?openwrt-sdk-.*\.tar\.(xz|zst)$' | head -1 || true)
	if [ -z "$line" ]; then
		echo "ERROR: no openwrt-sdk tarball in $SDK_RELEASE_BASE/sha256sums" >&2
		exit 1
	fi
	sha=$(echo "$line" | awk '{print $1}')
	name=$(echo "$line" | awk '{print $2}' | sed 's/^\*//')
	# Rewrite only the two values, preserving the pin file's commentary.
	sed -i \
		-e "s|^STARTWRT_SDK_URL=.*|STARTWRT_SDK_URL=$SDK_RELEASE_BASE/$name|" \
		-e "s|^STARTWRT_SDK_SHA256=.*|STARTWRT_SDK_SHA256=$sha|" \
		"$PROJECT_DIR/build/openwrt-sdk-version"
	echo "==> Pinned $name"
	echo "    sha256 $sha"
	echo "    Commit build/openwrt-sdk-version with the change."
	exit 0
fi

case "$STARTWRT_PREBUILT" in
"" | /*) ;;
*) STARTWRT_PREBUILT="$ROOT/$STARTWRT_PREBUILT" ;;
esac
if [ -z "$STARTWRT_PREBUILT" ] || [ ! -f "$STARTWRT_PREBUILT" ]; then
	echo "ERROR: STARTWRT_PREBUILT must point at the cross-built startwrt binary" >&2
	echo "       (make start-wrt-aarch64, start-wrt-x86_64 or start-wrt builds it)" >&2
	exit 1
fi
if [ -z "$STARTWRT_VERSION" ]; then
	echo "ERROR: STARTWRT_VERSION must name the package version" >&2
	exit 1
fi
if [ -z "$STARTWRT_PKGARCHES" ]; then
	echo "ERROR: STARTWRT_PKGARCHES must list the OpenWrt package architectures to label" >&2
	exit 1
fi
if [ -z "$OUT_PREFIX" ]; then
	echo "ERROR: OUT_PREFIX must name the destination path up to the architecture" >&2
	exit 1
fi
case "$STARTWRT_FEED_KEYRING" in
"" | /*) ;;
*) STARTWRT_FEED_KEYRING="$ROOT/$STARTWRT_FEED_KEYRING" ;;
esac
if [ -n "$STARTWRT_FEED" ] && [ ! -f "$STARTWRT_FEED_KEYRING" ]; then
	echo "ERROR: STARTWRT_FEED_KEYRING must name the keyring holding the feed's signing subkey" >&2
	exit 1
fi

sdk_prepare

# A package outside the SDK records its absolute path as the apk's origin.
rm -rf "$SDK_ROOT/package/startwrt"
cp -r "$ROOT/$PROJECT_DIR/package/startwrt" "$SDK_ROOT/package/startwrt"
if [ -n "$STARTWRT_FEED" ]; then
	node "$ROOT/$PROJECT_DIR/build/apk-key.mjs" public "$STARTWRT_FEED_KEYRING" \
		>"$SDK_ROOT/package/startwrt/files/startwrt.pem"
fi

# The SDK's top-level make repackages every kernel module the package depends on.
sdk_make() {
	make -C "$SDK_ROOT/package/startwrt" TOPDIR="$ROOT/$SDK_ROOT" "$@" \
		STARTWRT_SRC="$ROOT/$PROJECT_DIR" \
		STARTWRT_PREBUILT="$STARTWRT_PREBUILT" \
		STARTWRT_VERSION="$STARTWRT_VERSION" \
		STARTWRT_RELEASE="$STARTWRT_RELEASE" \
		STARTWRT_FEED="$STARTWRT_FEED" \
		STARTWRT_PKGARCH="$arch" >/dev/null
}
make -C "$SDK_ROOT" defconfig >/dev/null
mkdir -p "$(dirname "$OUT_PREFIX")"
for arch in $STARTWRT_PKGARCHES; do
	echo "==> Building startwrt apk for $arch (version $STARTWRT_VERSION)..."
	# The SDK's stamps cover package/startwrt alone, and its file name omits the architecture.
	sdk_make clean
	sdk_make compile

	mapfile -t apks < <(find "$SDK_ROOT/bin/packages" -name "startwrt-${STARTWRT_VERSION}-r*.apk")
	if [ "${#apks[@]}" -ne 1 ]; then
		echo "ERROR: expected one startwrt-$STARTWRT_VERSION .apk under $SDK_ROOT/bin/packages, found ${#apks[@]}" >&2
		[ "${#apks[@]}" -eq 0 ] || printf "       %s\n" "${apks[@]}" >&2
		exit 1
	fi
	labelled=$(sdk_apk_field "${apks[0]}" arch)
	if [ "$labelled" != "$arch" ]; then
		echo "ERROR: ${apks[0]} is labelled '$labelled', not $arch" >&2
		exit 1
	fi
	cp "${apks[0]}" "$OUT_PREFIX$arch.apk"
	echo "==> $OUT_PREFIX$arch.apk"
done
echo "    Sideload: make start-wrt-update-apk STARTWRT_REMOTE=root@<router>"
