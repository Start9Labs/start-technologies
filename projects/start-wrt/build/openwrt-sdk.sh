# Sourced from the repo root by build-apk.sh and apk-feed.sh: the pinned
# upstream OpenWrt SDK, unpacked in $SDK_ROOT (disposable, like openwrt/).

PROJECT_DIR=projects/start-wrt
SDK_DIR="$PROJECT_DIR/sdk"
SDK_ROOT="$SDK_DIR/current"
SDK_TARGET_PATH="targets/mediatek/filogic"

source "$PROJECT_DIR/build/openwrt-version"     # OPENWRT_VERSION
source "$PROJECT_DIR/build/openwrt-sdk-version" # STARTWRT_SDK_URL, STARTWRT_SDK_SHA256

SDK_RELEASE_BASE="https://downloads.openwrt.org/releases/$OPENWRT_VERSION/$SDK_TARGET_PATH"

# Holds the SDK workspace for the rest of the caller's run; concurrent runs take turns.
sdk_prepare() {
	if [ -z "$STARTWRT_SDK_URL" ] || [ -z "$STARTWRT_SDK_SHA256" ]; then
		echo "ERROR: SDK pin is empty — run '$PROJECT_DIR/build/build-apk.sh --pin' first" >&2
		return 1
	fi
	mkdir -p "$SDK_DIR"
	exec 9>"$SDK_DIR/.lock"
	flock 9

	local tarball stamp
	tarball="$SDK_DIR/dl/$(basename "$STARTWRT_SDK_URL")"
	if ! sdk_tarball_ok "$tarball"; then
		echo "==> Downloading $(basename "$STARTWRT_SDK_URL")..."
		mkdir -p "$SDK_DIR/dl"
		curl -fL --retry 3 -o "$tarball" "$STARTWRT_SDK_URL"
		if ! sdk_tarball_ok "$tarball"; then
			echo "ERROR: $tarball does not match STARTWRT_SDK_SHA256" >&2
			echo "       (re-run --pin if a new SDK build is intentional)." >&2
			rm -f "$tarball"
			return 1
		fi
	fi

	stamp="$SDK_DIR/.extracted-$STARTWRT_SDK_SHA256"
	if [ ! -f "$stamp" ]; then
		echo "==> Extracting SDK..."
		rm -rf "$SDK_ROOT" "$SDK_DIR"/.extracted-*
		mkdir -p "$SDK_ROOT"
		case "$tarball" in
		*.tar.zst) tar --zstd -xf "$tarball" --strip-components=1 -C "$SDK_ROOT" ;;
		*) tar -xf "$tarball" --strip-components=1 -C "$SDK_ROOT" ;;
		esac
		touch "$stamp"
	fi
}

sdk_tarball_ok() {
	[ -f "$1" ] && echo "$STARTWRT_SDK_SHA256  $1" | sha256sum -c --quiet - 2>/dev/null
}

# apk-tools as the pinned release ships it, which routers on that release run.
sdk_apk() {
	"$SDK_ROOT/staging_dir/host/bin/apk" "$@"
}

# One field of a package's or index's metadata.
sdk_apk_field() {
	sdk_apk adbdump "$1" | sed -n "s/^  $2: //p" | head -1
}
