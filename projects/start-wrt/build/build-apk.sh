#!/bin/bash
set -eo pipefail

# Usage: build-apk.sh --pin     writes the SDK pin to build/openwrt-sdk-version
#        STARTWRT_PREBUILT=<aarch64 binary> STARTWRT_VERSION=<version> OUT=<.apk> build-apk.sh

ROOT="$(git rev-parse --show-toplevel)"
cd "$ROOT"
PROJECT_DIR=projects/start-wrt
SDK_DIR="$PROJECT_DIR/sdk"
SDK_TARGET_PATH="targets/mediatek/filogic"

source "$PROJECT_DIR/build/openwrt-version"     # OPENWRT_VERSION
source "$PROJECT_DIR/build/openwrt-sdk-version" # STARTWRT_SDK_URL, STARTWRT_SDK_SHA256

RELEASE_BASE="https://downloads.openwrt.org/releases/$OPENWRT_VERSION/$SDK_TARGET_PATH"

if [ "$1" = "--pin" ]; then
	echo "==> Resolving SDK for OpenWrt $OPENWRT_VERSION ($SDK_TARGET_PATH)..."
	sums=$(curl -fsSL "$RELEASE_BASE/sha256sums")
	line=$(echo "$sums" | grep -E ' \*?openwrt-sdk-.*\.tar\.(xz|zst)$' | head -1)
	if [ -z "$line" ]; then
		echo "ERROR: no openwrt-sdk tarball in $RELEASE_BASE/sha256sums" >&2
		exit 1
	fi
	sha=$(echo "$line" | awk '{print $1}')
	name=$(echo "$line" | awk '{print $2}' | sed 's/^\*//')
	# Rewrite only the two values, preserving the pin file's commentary.
	sed -i \
		-e "s|^STARTWRT_SDK_URL=.*|STARTWRT_SDK_URL=$RELEASE_BASE/$name|" \
		-e "s|^STARTWRT_SDK_SHA256=.*|STARTWRT_SDK_SHA256=$sha|" \
		"$PROJECT_DIR/build/openwrt-sdk-version"
	echo "==> Pinned $name"
	echo "    sha256 $sha"
	echo "    Commit build/openwrt-sdk-version with the change."
	exit 0
fi

if [ -z "$STARTWRT_SDK_URL" ] || [ -z "$STARTWRT_SDK_SHA256" ]; then
	echo "ERROR: SDK pin is empty — run '$PROJECT_DIR/build/build-apk.sh --pin' first" >&2
	exit 1
fi
if [ -z "$STARTWRT_PREBUILT" ] || [ ! -f "$STARTWRT_PREBUILT" ]; then
	echo "ERROR: STARTWRT_PREBUILT must point at the cross-built startwrt binary" >&2
	echo "       (make start-wrt-aarch64 builds it)" >&2
	exit 1
fi
if [ -z "$OUT" ]; then
	echo "ERROR: OUT must name the destination .apk path" >&2
	exit 1
fi

# --- 1. Acquire + verify + extract the SDK ---
TARBALL="$SDK_DIR/dl/$(basename "$STARTWRT_SDK_URL")"
sdk_tarball_ok() {
	[ -f "$TARBALL" ] && echo "$STARTWRT_SDK_SHA256  $TARBALL" | sha256sum -c --quiet - 2>/dev/null
}
if ! sdk_tarball_ok; then
	echo "==> Downloading $(basename "$STARTWRT_SDK_URL")..."
	mkdir -p "$SDK_DIR/dl"
	curl -fL --retry 3 -o "$TARBALL" "$STARTWRT_SDK_URL"
	if ! sdk_tarball_ok; then
		echo "ERROR: $TARBALL does not match STARTWRT_SDK_SHA256" >&2
		echo "       (re-run --pin if a new SDK build is intentional)." >&2
		rm -f "$TARBALL"
		exit 1
	fi
fi

SDK_ROOT="$SDK_DIR/current"
STAMP="$SDK_DIR/.extracted-$STARTWRT_SDK_SHA256"
if [ ! -f "$STAMP" ]; then
	echo "==> Extracting SDK..."
	rm -rf "$SDK_ROOT" "$SDK_DIR"/.extracted-*
	mkdir -p "$SDK_ROOT"
	case "$TARBALL" in
	*.tar.zst) tar --zstd -xf "$TARBALL" --strip-components=1 -C "$SDK_ROOT" ;;
	*) tar -xf "$TARBALL" --strip-components=1 -C "$SDK_ROOT" ;;
	esac
	touch "$STAMP"
fi

# --- 2. Wire in our package + build ---
ln -sfn "$ROOT/$PROJECT_DIR/package/startwrt" "$SDK_ROOT/package/startwrt"

echo "==> Building startwrt apk (version $STARTWRT_VERSION)..."
make -C "$SDK_ROOT" defconfig >/dev/null
make -C "$SDK_ROOT" "package/startwrt/compile" -j"$(nproc)" \
	STARTWRT_SRC="$ROOT/$PROJECT_DIR" \
	STARTWRT_PREBUILT="$ROOT/$STARTWRT_PREBUILT" \
	STARTWRT_VERSION="$STARTWRT_VERSION"

# --- 3. Collect the artifact ---
apk=$(find "$SDK_ROOT/bin/packages" -name "startwrt-${STARTWRT_VERSION}*.apk" | head -1)
if [ -z "$apk" ]; then
	echo "ERROR: SDK build produced no startwrt .apk under $SDK_ROOT/bin/packages" >&2
	exit 1
fi
mkdir -p "$(dirname "$OUT")"
cp "$apk" "$OUT"
echo "==> $OUT"
echo "    Sideload: make start-wrt-apk-update STARTWRT_REMOTE=root@<router>"
