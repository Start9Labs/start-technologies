#!/bin/bash
set -eo pipefail

# Usage: build-apk.sh --pin     writes the SDK pin to build/openwrt-sdk-version
#        STARTWRT_PREBUILT=<binary for those architectures> STARTWRT_VERSION=<version> \
#          STARTWRT_PKGARCHES="<OpenWrt package architectures>" OUT_PREFIX=<path prefix> build-apk.sh
#        Writes <OUT_PREFIX><architecture>.apk for each architecture.
#        A relative STARTWRT_PREBUILT is taken from the repo root.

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
	line=$(echo "$sums" | grep -E ' \*?openwrt-sdk-.*\.tar\.(xz|zst)$' | head -1 || true)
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
case "$STARTWRT_PREBUILT" in
"" | /*) ;;
*) STARTWRT_PREBUILT="$ROOT/$STARTWRT_PREBUILT" ;;
esac
if [ -z "$STARTWRT_PREBUILT" ] || [ ! -f "$STARTWRT_PREBUILT" ] || [ ! -f "$(dirname "$STARTWRT_PREBUILT")/startwrt-dnsfwd" ]; then
	echo "ERROR: STARTWRT_PREBUILT must point at the cross-built startwrt binary, with startwrt-dnsfwd beside it" >&2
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

# Concurrent builds share the SDK workspace.
mkdir -p "$SDK_DIR"
exec 9>"$SDK_DIR/.lock"
flock 9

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

# A package outside the SDK records its absolute path as the apk's origin.
rm -rf "$SDK_ROOT/package/startwrt"
cp -r "$ROOT/$PROJECT_DIR/package/startwrt" "$SDK_ROOT/package/startwrt"

# The SDK's top-level make repackages every kernel module the package depends on.
sdk_make() {
	make -C "$SDK_ROOT/package/startwrt" TOPDIR="$ROOT/$SDK_ROOT" "$@" \
		STARTWRT_SRC="$ROOT/$PROJECT_DIR" \
		STARTWRT_PREBUILT="$STARTWRT_PREBUILT" \
		STARTWRT_VERSION="$STARTWRT_VERSION" \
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
	labelled=$("$SDK_ROOT/staging_dir/host/bin/apk" adbdump "${apks[0]}" | sed -n 's/^  arch: //p')
	if [ "$labelled" != "$arch" ]; then
		echo "ERROR: ${apks[0]} is labelled '$labelled', not $arch" >&2
		exit 1
	fi
	cp "${apks[0]}" "$OUT_PREFIX$arch.apk"
	echo "==> $OUT_PREFIX$arch.apk"
done
echo "    Sideload: make start-wrt-update-apk STARTWRT_REMOTE=root@<router>"
