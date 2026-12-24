#!/bin/bash
set -euo pipefail
ROOT=$(realpath "$(dirname "${BASH_SOURCE[0]}")/../../../..")
WORK=$(mktemp -d)
trap 'rm -rf -- "$WORK"' EXIT
awk '
/^BOOT_KERNEL=/ { found=1 }
found == 1 && /^$/ { found=0 }
/^if \[ -n .*KVER/ { found=2 }
found == 2 && /^if \[ "\$\{IB_SUITE\}" = trixie \]/ { exit }
found { gsub(/\\\$/, "$"); print }
' "$ROOT/projects/start-os/build/image-recipe/build.sh" > "$WORK/kbuild.sh"
sed -i "s|/usr/lib/startos/scripts/list-boot-kernels /boot|\"$ROOT/projects/start-os/build/lib/scripts/list-boot-kernels\" \"$WORK/boot\"|" "$WORK/kbuild.sh"
mkdir "$WORK/bin" "$WORK/boot"
cat > "$WORK/bin/apt-cache" <<'EOF'
#!/bin/bash
[ "$*" = 'depends linux-headers-target-abi' ] || exit 1
printf '  Depends: linux-kbuild-from-header-metadata\n'
EOF
cat > "$WORK/bin/apt-get" <<'EOF'
#!/bin/bash
printf '%s\n' "$*" > "$RESULTS_DIR/kbuild-installed"
EOF
chmod +x "$WORK/bin/"*
for stem in vmlinuz vmlinux; do
    touch "$WORK/boot/$stem-target-abi"
    RESULTS_DIR="$WORK" PATH="$WORK/bin:$PATH" bash "$WORK/kbuild.sh"
    grep -Fxq 'install -y linux-kbuild-from-header-metadata' "$WORK/kbuild-installed"
    rm "$WORK/boot/$stem-target-abi" "$WORK/kbuild-installed"
done
printf 'target kbuild selection test passed\n'
