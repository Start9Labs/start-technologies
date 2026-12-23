#!/usr/bin/env bash
#
# Usage: verify-release.sh <keyring> <InRelease> <output-Release>
#
# Writes the signed Release. Trust comes only from the supplied keyring.
set -euo pipefail

keyring=$1
inrelease=$2
release=$3
case "$keyring" in
    /*) ;;
    *) keyring="$PWD/$keyring" ;;
esac

# Keyboxd ignores --keyring in the publisher's GnuPG home.
home=$(mktemp -d)
trap 'rm -rf "$home"' EXIT

# gpg --decrypt exits 0 on unsigned OpenPGP data.
status=$(gpg --no-options --homedir "$home" --no-autostart --no-default-keyring \
    --keyring "$keyring" --batch --yes --status-fd 1 --output "$release" --decrypt "$inrelease")
if ! grep -q '^\[GNUPG:\] VALIDSIG ' <<< "$status"; then
    echo "no valid signature in $inrelease" >&2
    exit 1
fi
