#!/usr/bin/env node
import { execFileSync } from 'node:child_process'
import { rmSync } from 'node:fs'
import { requiredManifestCapabilities } from './check-cli.mjs'

const [output, ...args] = process.argv.slice(2)
try {
  execFileSync('start-cli', ['s9pk', 'pack', ...args, '-o', output], {
    stdio: 'inherit',
  })
  if (requiredManifestCapabilities.length) {
    const manifest = JSON.parse(
      execFileSync(
        'start-cli',
        ['s9pk', 'inspect', output, 'cat', 'manifest.json'],
        {
          encoding: 'utf8',
        },
      ),
    )
    const missing = requiredManifestCapabilities.filter(
      field => manifest[field] !== true,
    )
    if (missing.length)
      throw new Error(
        `The packer did not preserve ${missing.join(', ')}. Upgrade start-cli to a build that supports these manifest fields.`,
      )
  }
} catch (error) {
  rmSync(output, { force: true })
  throw error
}
