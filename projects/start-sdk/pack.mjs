#!/usr/bin/env node
import { execFileSync } from 'node:child_process'
import { rmSync, writeFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { requiresSharedVolumes } from './check-cli.mjs'
import {
  currentBranch,
  isPreviewBranch,
  previewMarker,
} from './preview-branch.mjs'

function syncPreviewMarker(preview) {
  const marker = resolve('javascript', previewMarker)
  if (preview) {
    try {
      writeFileSync(marker, '', { flag: 'wx', mode: 0o644 })
    } catch (error) {
      if (error?.code !== 'EEXIST') throw error
    }
  } else {
    rmSync(marker, { force: true })
  }
}

const [output, ...args] = process.argv.slice(2)
const branch = process.env.STARTOS_BUILD_BRANCH ?? currentBranch()
syncPreviewMarker(isPreviewBranch(branch))
try {
  execFileSync('start-cli', ['s9pk', 'pack', ...args, '-o', output], {
    stdio: 'inherit',
  })
  if (requiresSharedVolumes) {
    const manifest = JSON.parse(
      execFileSync(
        'start-cli',
        ['s9pk', 'inspect', output, 'cat', 'manifest.json'],
        {
          encoding: 'utf8',
        },
      ),
    )
    if (manifest.sharedVolumes !== true)
      throw new Error(
        'The packer did not preserve sharedVolumes. Upgrade start-cli to a volume-capable build.',
      )
  }
} catch (error) {
  rmSync(output, { force: true })
  throw error
}
