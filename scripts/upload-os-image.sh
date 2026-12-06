#!/bin/bash
set -euo pipefail

if [[ $# -ne 2 ]]; then
    >&2 echo "usage: $0 <REMOTE> <IMAGE>"
    exit 2
fi
REMOTE=$1
IMAGE=$2
SIZE=$(wc -c < "$IMAGE")
CHECKSUM=$(b3sum --no-names -- "$IMAGE")
printf 'Uploading %s bytes (BLAKE3 %s)\n' "$SIZE" "$CHECKSUM"
SSH=(ssh)
if [[ -n ${SSHPASS:-} ]]; then
    SSH=(sshpass -p "$SSHPASS" ssh)
fi
# Older receivers cannot reserve the upload through publication.
"${SSH[@]}" "$REMOTE" "if ! test -x /usr/lib/startos/scripts/receive-os-image; then echo 'Server lacks safe image-upload support (receive-os-image); no image was uploaded' >&2; exit 69; fi; exec sudo /usr/lib/startos/scripts/receive-os-image $SIZE $CHECKSUM" < "$IMAGE"
