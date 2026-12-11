#!/bin/bash
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../../../.."
output=${1:?repository-relative test executable output required}
ENVIRONMENT=${ENVIRONMENT:-}
source ./shared-libs/crates/start-core/build/test-env.sh
messages=$(mktemp)
trap 'rm -f "$messages"' EXIT
rust-zig-builder cargo test "${TEST_ARGS[@]}" --no-run --message-format=json-render-diagnostics >"$messages"
binary=$(node --input-type=module - "$messages" <<'NODE'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
const artifacts = readFileSync(process.argv[2], 'utf8')
  .trim().split('\n').filter(Boolean).map(line => JSON.parse(line))
  .filter(message => message.reason === 'compiler-artifact'
    && message.target.name === 'start_core'
    && message.profile.test && message.executable)
assert.equal(artifacts.length, 1, 'Expected one start-core test executable')
console.log(artifacts[0].executable)
NODE
)
rust-zig-builder sh -euc '
    mkdir -p -- "$(dirname "$1")"
    cp --preserve=mode -- "$2" "$1"
    chown "$3:$4" "$1"
' sh "$output" "$binary" "$UID" "$(id -g)"
