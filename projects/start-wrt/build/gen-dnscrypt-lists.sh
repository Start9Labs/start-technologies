#!/usr/bin/env bash
# Regenerate backend/ctrl/assets/dnscrypt/ from DNSCrypt's signed public
# resolver and relay lists.
#
# The router ships these snapshots instead of downloading the lists, so it
# never contacts DNSCrypt's list hosts. Each list is stored gzipped beside its
# minisign signature. This script keeps only a list that matches its
# signature, trying each source in turn: a CDN can serve a list and a
# signature from different days. The `shipped_lists_match_their_signatures`
# test in backend/ctrl/src/dnscrypt_lists.rs checks the committed copies
# again. Re-run this script alongside a release, run `make start-wrt-test`,
# and commit the refreshed assets.
#
# Usage: ./gen-dnscrypt-lists.sh   (needs curl, gzip and openssl 3)

set -euo pipefail

cd "$(dirname "$0")"
OUT="../backend/ctrl/assets/dnscrypt"
# The key that DNSCrypt/dnscrypt-resolvers publishes in its minisign.pub.
PUBLIC_KEY="RWQf6LRCGA9i53mlYecO4IzT51TGPpvWucNSCh1CBM0QTaLn73Y7GFO3"
SOURCES=(
  "https://raw.githubusercontent.com/DNSCrypt/dnscrypt-resolvers/master/v3"
  "https://download.dnscrypt.info/resolvers-list/v3"
)

workdir=$(mktemp -d)
trap 'rm -rf "$workdir"' EXIT

# Ed25519 public key in DER: the SubjectPublicKeyInfo prefix, then the 32 key
# bytes that follow minisign's 2-byte algorithm and 8-byte key ID.
key_id=$(base64 -d <<< "$PUBLIC_KEY" | head -c 10 | tail -c 8 | od -An -tx1 | tr -d ' \n')
{
  printf '\x30\x2a\x30\x05\x06\x03\x2b\x65\x70\x03\x21\x00'
  base64 -d <<< "$PUBLIC_KEY" | tail -c 32
} > "$workdir/key.der"
openssl pkey -pubin -inform DER -in "$workdir/key.der" -out "$workdir/key.pem"

# Checks a list against the second line of its minisign signature.
verify() {
  local list=$1 minisig=$2 raw="$workdir/sig.raw" message
  sed -n 2p "$minisig" | base64 -d > "$raw"
  [ "$(head -c 10 "$raw" | tail -c 8 | od -An -tx1 | tr -d ' \n')" = "$key_id" ] || return 1
  tail -c 64 "$raw" > "$workdir/sig.bin"
  case "$(head -c 2 "$raw")" in
    Ed) message=$list ;;
    ED)
      message="$workdir/prehash"
      openssl dgst -blake2b512 -binary "$list" > "$message"
      ;;
    *) return 1 ;;
  esac
  openssl pkeyutl -verify -pubin -inkey "$workdir/key.pem" -rawin \
    -in "$message" -sigfile "$workdir/sig.bin" > /dev/null 2>&1
}

mkdir -p "$OUT"
for name in public-resolvers.md relays.md; do
  found=
  for source in "${SOURCES[@]}"; do
    if curl -fsS -o "$workdir/$name" "$source/$name" \
      && curl -fsS -o "$workdir/$name.minisig" "$source/$name.minisig" \
      && verify "$workdir/$name" "$workdir/$name.minisig"; then
      found=$source
      break
    fi
    echo "$source/$name doesn't match its signature" >&2
  done
  [ -n "$found" ] || { echo "no source has a signed $name" >&2; exit 1; }
  gzip -9n < "$workdir/$name" > "$OUT/$name.gz"
  cp "$workdir/$name.minisig" "$OUT/$name.minisig"
  echo "$name from $found"
done

ls -l "$OUT"
