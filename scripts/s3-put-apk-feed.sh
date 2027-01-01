#!/bin/bash

# Uploads an apk feed that projects/start-wrt/build/apk-feed.sh wrote. Its public key
# and every package go up once, through s3-put-once.sh; each architecture's index then
# replaces the one before it, so an index never names a package missing from the bucket.
# Usage: s3-put-apk-feed.sh <feed dir> <s3 prefix>

set -uo pipefail

dir=$1
prefix=$2
indexes=("$dir"/*/packages.adb)
if [ ! -f "${indexes[0]}" ]; then
  echo "::error::$dir holds no <architecture>/packages.adb."
  exit 1
fi

status=0
"$(dirname "$0")/s3-put-once.sh" "$dir/startwrt.pem" "$prefix/startwrt.pem" || status=1
for index in "${indexes[@]}"; do
  arch_dir=$(dirname "$index")
  for package in "$arch_dir"/*.apk; do
    "$(dirname "$0")/s3-put-once.sh" "$package" "$prefix/$(basename "$arch_dir")/$(basename "$package")" || status=1
  done
done
[ "$status" = 0 ] || exit 1

for index in "${indexes[@]}"; do
  echo "Publishing $index..."
  s3cmd put -P --add-header='Cache-Control: max-age=300' \
    "$index" "$prefix/$(basename "$(dirname "$index")")/packages.adb" || exit 1
done
