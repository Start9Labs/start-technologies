#!/bin/bash
set -euo pipefail
root=$(cd "$(dirname "$0")/../../../.." && pwd)
cd "$root"
source_archive=target/grub-query-source/grub-query-source.tar.gz
source_hash=$(sha256sum "$source_archive" | cut -d' ' -f1)
image=$(mktemp)
trap 'rm -f "$image"' EXIT
build=(docker build --build-arg "GRUB_SOURCE_SHA256=$source_hash" -f projects/start-os/build/tests/grub-query.Dockerfile .)
"${build[@]}" --target builder --load --iidfile "$image"
output=${GRUB_QUERY_OUTPUT:-target/grub-query}
"${build[@]}" --target export --output "type=local,dest=$output"
mounts=()
for name in startos-grub-query grub-hostfs-read-test startos-source.tar.gz COPYING; do
    mounts+=(--mount "type=bind,source=$(realpath "$output/$name"),target=/output/$name,readonly")
done
docker run --rm --network none --read-only --cap-drop ALL --user 65534:65534 \
    --tmpfs /query:rw,nosuid,nodev,noexec,mode=1777 \
    "${mounts[@]}" \
    "$(<"$image")" node --test /grub-query-test.mjs
