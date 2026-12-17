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
SCRIPTS="$(dirname -- "${BASH_SOURCE[0]}")/../projects/start-os/build/lib/scripts"
COMMAND=$(cat <<'EOF'
set -euo pipefail
if test -x /usr/lib/startos/scripts/receive-os-image; then
    exec /usr/lib/startos/scripts/receive-os-image "$@"
fi
umask 077
directory=$(mktemp -d /run/startos-image-upload.XXXXXX)
trap 'rm -rf -- "$directory"' EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM
EOF
)
# Bootstrap code travels in argv; stdin contains only the image.
for name in receive-os-image os-image-store prune-boot \
    os-image-lock-name os-image-lock-fd-name os-public-source-cache-name \
    os-public-source-prune-name os-image-prune-name; do
    COMMAND+=$'\n'"base64 --decode > \"\$directory/$name\" <<'STARTOS_HELPER'"$'\n'
    COMMAND+=$(base64 < "$SCRIPTS/$name")
    COMMAND+=$'\nSTARTOS_HELPER\n'
done
COMMAND+=$'\nchmod 700 "$directory/receive-os-image" "$directory/prune-boot"\n"$directory/receive-os-image" "$@"'
printf -v COMMAND "'%s'" "${COMMAND//\'/\'\\\'\'}"
printf -v ARGUMENTS '%q %q' "$SIZE" "$CHECKSUM"
"${SSH[@]}" "$REMOTE" "sudo bash -c $COMMAND -- $ARGUMENTS" < "$IMAGE"
