#!/bin/bash

cd "$(dirname "${BASH_SOURCE[0]}")"

set -e

node -e '
const fs = require("fs")
const [gitHash] = process.argv.slice(1)
const source = fs.existsSync("config.json") ? "config.json" : "config-sample.json"
const config = JSON.parse(fs.readFileSync(source, "utf8"))
Object.assign(config, { useMocks: false, gitHash })
fs.writeFileSync("config.json", JSON.stringify(config, null, 2) + "\n")
' "$(cat ../build/env/GIT_HASH.txt)"
