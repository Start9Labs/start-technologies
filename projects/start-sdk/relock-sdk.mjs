#!/usr/bin/env node
// Usage: node relock-sdk.mjs
// Rewrites the @start9labs/start-sdk entries of the service package's
// package-lock.json in the working directory: from npm once it serves the
// pinned version, otherwise from the SDK this checkout builds. A lock whose SDK
// entry carries an integrity hash is left as it is.
import { readFileSync, writeFileSync } from 'node:fs'
import {
  buildSdk,
  forgetSdk,
  isPublished,
  lockPath,
  overlayNpm,
  readJson,
  run,
  runMain,
  sdkLockPath,
  sdkName,
  writeJson,
  Failure,
} from './sdk-pin.mjs'

// npm records the SDK's bundled dependencies only after extracting it.
const maxInstalls = 3

async function main() {
  const original = readFileSync(lockPath)
  const lock = JSON.parse(original)
  const entry = lock.packages?.[sdkLockPath]
  if (!entry || entry.integrity) {
    console.log(`${lockPath} pins no unpublished ${sdkName}.`)
    return
  }
  forgetSdk(lock.packages)
  const npm = isPublished(entry.version)
    ? ['npm']
    : overlayNpm(await buildSdk(entry.version, {}))
  try {
    writeJson(lockPath, lock)
    for (let install = 0; install < maxInstalls; install++) {
      const before = readFileSync(lockPath, 'utf8')
      await run(npm[0], [
        ...npm.slice(1),
        'install',
        '--ignore-scripts',
        '--no-audit',
        '--no-fund',
      ])
      if (readFileSync(lockPath, 'utf8') === before) return
    }
    throw new Failure(`${lockPath} still changed after ${maxInstalls} installs`)
  } catch (error) {
    writeFileSync(lockPath, original)
    throw error
  }
}

await runMain(main)
