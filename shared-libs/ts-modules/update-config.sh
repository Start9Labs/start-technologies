#!/bin/bash

# Run from the repo root (the Angular workspace root); config.json lives there.
cd "$(dirname "${BASH_SOURCE[0]}")/../.."

set -e

if [[ "$(cat build/env/ENVIRONMENT.txt)" =~ (^|-)beta($|-) ]]; then
    BETA='beta-'
fi

node -e '
const fs = require("fs")
const [gitHash, defaultRegistry] = process.argv.slice(1)
const source = fs.existsSync("config.json") ? "config.json" : "shared-libs/ts-modules/config-sample.json"
const config = JSON.parse(fs.readFileSync(source, "utf8"))
Object.assign(config, { useMocks: false, gitHash, defaultRegistry })
fs.writeFileSync("config.json", JSON.stringify(config, null, 2) + "\n")
' "$(cat build/env/GIT_HASH.txt)" "https://${BETA}registry.start9.com"
