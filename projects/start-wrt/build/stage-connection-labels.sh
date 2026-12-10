#!/bin/bash
# Writes the fw4 include for each connection label into the named directory.
set -eo pipefail

mkdir -p "$1"
for n in $(seq 0 127); do
    printf 'ct label set %d comment "!startwrt: connection label %d"\n' "$n" "$n" >"$1/$n.nft"
done
