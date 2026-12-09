#!/bin/bash
set -eo pipefail

cd "$(git rev-parse --show-toplevel)"
PROJECT_DIR=projects/start-wrt
source ./build/rust-build-profile.sh

ARCH=${ARCH:-riscv64}
RUST_ARCH=${RUST_ARCH:-riscv64gc}
set_build_profile
# The Rust crates are members of the monorepo workspace, so the binary lands in
# the workspace-root target/ (not the old backend/target/).
RUST_TARGET_DIR="target/${RUST_ARCH}-unknown-linux-musl/${PROFILE}"
FILES_DIR="$PROJECT_DIR/openwrt/files"

echo "==> Staging files into ${FILES_DIR}..."

# Clean previous staging
rm -rf "${FILES_DIR}"

# Single binary + symlinks for backward compatibility
mkdir -p "${FILES_DIR}/usr/bin"
cp "${RUST_TARGET_DIR}/startwrt" "${FILES_DIR}/usr/bin/startwrt"
ln -s startwrt "${FILES_DIR}/usr/bin/startwrt-ctrld"
ln -s startwrt "${FILES_DIR}/usr/bin/startwrt-cli"

# UCI config defaults from firstboot_config/
mkdir -p "${FILES_DIR}/etc/config"
for f in "$PROJECT_DIR"/backend/firstboot_config/*; do
    cp "$f" "${FILES_DIR}/etc/config/$(basename "$f")"
done

# Shared with the apk. The inittab needs respawnlate; askfirst never receives
# Enter here, and procd never restarts the entry.
rsync -a "$PROJECT_DIR"/backend/files/ "${FILES_DIR}"/

# Hotplug scripts
mkdir -p "${FILES_DIR}/etc/hotplug.d/iface"
for f in "$PROJECT_DIR"/backend/hotplug/99-startwrt-*; do
    cp "$f" "${FILES_DIR}/etc/hotplug.d/iface/$(basename "$f")"
    chmod +x "${FILES_DIR}/etc/hotplug.d/iface/$(basename "$f")"
done

# fw4 auto-includes these into `table inet fw4`. They must not go in
# /etc/nftables.d, which sysupgrade restores over the image.
mkdir -p "${FILES_DIR}/usr/share/nftables.d/table-pre"
for f in "$PROJECT_DIR"/backend/nftables/*.nft; do
    cp "$f" "${FILES_DIR}/usr/share/nftables.d/table-pre/$(basename "$f")"
done

# fw4 auto-includes these at the top level, outside `table inet fw4`.
mkdir -p "${FILES_DIR}/usr/share/nftables.d/ruleset-pre"
for f in "$PROJECT_DIR"/backend/nftables/ruleset-pre/*.nft; do
    cp "$f" "${FILES_DIR}/usr/share/nftables.d/ruleset-pre/$(basename "$f")"
done

# fw4 auto-includes these at the top of the fw4 chain their directory names.
for f in "$PROJECT_DIR"/backend/nftables/chain-pre/*/*.nft; do
    chain=$(basename "$(dirname "$f")")
    mkdir -p "${FILES_DIR}/usr/share/nftables.d/chain-pre/$chain"
    cp "$f" "${FILES_DIR}/usr/share/nftables.d/chain-pre/$chain/$(basename "$f")"
done

# fw4 auto-includes these at the bottom of the fw4 chain their directory names.
for f in "$PROJECT_DIR"/backend/nftables/chain-post/*/*.nft; do
    chain=$(basename "$(dirname "$f")")
    mkdir -p "${FILES_DIR}/usr/share/nftables.d/chain-post/$chain"
    cp "$f" "${FILES_DIR}/usr/share/nftables.d/chain-post/$chain/$(basename "$f")"
done

echo "==> Staging complete."
