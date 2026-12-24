#!/usr/bin/env node
import { execFileSync } from 'node:child_process'
import { realpathSync } from 'node:fs'
import { createRequire } from 'node:module'
import { resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { Version } from '@start9labs/start-core/exver'

const { manifest } = createRequire(import.meta.url)(
  resolve('javascript/index.js'),
)
/** The first start-cli release that packs each manifest opt-in. */
const CLI_FLOORS = {
  sharedVolumes: '3.0.0',
  smtp: '4.0.0',
}

export const requiredManifestCapabilities = Object.keys(CLI_FLOORS).filter(
  field => manifest[field] === true,
)

function checkCli() {
  if (!requiredManifestCapabilities.length) return
  const installed = execFileSync('start-cli', ['--version'], {
    encoding: 'utf8',
  })
    .trim()
    .replace(/^start-cli\s+/, '')
  const version = Version.parse(installed)
  const unsupported = requiredManifestCapabilities.filter(
    field => version.compare(Version.parse(CLI_FLOORS[field])) === 'less',
  )
  if (unsupported.length) {
    throw new Error(
      unsupported
        .map(
          field =>
            `Packages declaring ${field} require start-cli ${CLI_FLOORS[field]} or later`,
        )
        .join('; ') + `; found ${installed}`,
    )
  }
}

if (
  process.argv[1] &&
  realpathSync(process.argv[1]) === fileURLToPath(import.meta.url)
)
  checkCli()
